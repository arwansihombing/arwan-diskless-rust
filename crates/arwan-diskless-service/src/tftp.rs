//! Pure-Rust concurrent TFTP server (RFC 1350, RFC 2347/2348/2349, RFC 7440).
//!
//! Supports `blksize` (8..=65464), `tsize`, `timeout` (1..=255), and `windowsize` (1..=64).
//! Each RRQ spawns an isolated Tokio task on an ephemeral UDP port for 60+ concurrent clients.

use crate::logger;
use arwan_shared::ServerConfig;
use std::fs;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;

const OP_RRQ: u16 = 1;
const OP_DATA: u16 = 3;
const OP_ACK: u16 = 4;
const OP_ERROR: u16 = 5;
const OP_OACK: u16 = 6;

const ERR_NOT_DEFINED: u16 = 0;
const ERR_FILE_NOT_FOUND: u16 = 1;
const ERR_ACCESS_VIOLATION: u16 = 2;

const DEFAULT_BLKSIZE: usize = 512;
const DEFAULT_TIMEOUT_SECS: u64 = 3;
const DEFAULT_WINDOWSIZE: usize = 1;
const MAX_RETRIES: usize = 5;

#[derive(Default)]
pub struct TftpMetrics {
    pub requests_total: AtomicU64,
    pub active_transfers: AtomicU64,
    pub completed_transfers: AtomicU64,
    pub failed_transfers: AtomicU64,
    pub bytes_sent: AtomicU64,
}

/// Ensures `tftp_root` exists and seeds documentation + a 64 KB test payload if absent.
pub fn ensure_tftp_root(root: &str) -> Result<(), String> {
    let dir = Path::new(root);
    if !dir.exists() {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Gagal membuat direktori TFTP {}: {}", root, e))?;
    }

    let readme = dir.join("README.txt");
    if !readme.exists() {
        let text = concat!(
            "Arwan Diskless TFTP Root\r\n",
            "========================\r\n",
            "Letakkan file boot resmi di direktori ini:\r\n",
            "- bootmgfw.efi   (Windows 11 signed UEFI bootloader untuk Secure Boot)\r\n",
            "- ipxe.efi       (opsional: signed iPXE jika memakai chainload)\r\n",
            "- undionly.kpxe  (opsional: legacy BIOS PXE)\r\n",
            "\r\n",
            "Catatan: arwan-pxe-test.bin adalah file uji 64 KB untuk verifikasi TFTP.\r\n"
        );
        let _ = fs::write(readme, text);
    }

    let test_bin = dir.join("arwan-pxe-test.bin");
    if !test_bin.exists() {
        let mut data = Vec::with_capacity(65_536);
        for i in 0..65_536usize {
            data.push((i % 251) as u8);
        }
        let _ = fs::write(test_bin, data);
    }

    Ok(())
}

/// Safely resolves a TFTP filename strictly within `root`, blocking path traversal.
pub fn resolve_safe_path(root: &Path, requested: &str) -> Result<PathBuf, &'static str> {
    if requested.is_empty() || requested.contains('\0') {
        return Err("Nama file tidak valid");
    }

    // Normalize slashes and strip leading '/' or '\'
    let normalized = requested.replace('\\', "/");
    let trimmed = normalized.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains(':') {
        return Err("Akses path absolut ditolak");
    }

    let rel = Path::new(trimmed);
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err("Path traversal tidak diizinkan"),
        }
    }

    let canon_root = root
        .canonicalize()
        .map_err(|_| "Direktori TFTP root tidak ditemukan")?;
    let candidate = canon_root.join(rel);
    let canon_file = candidate.canonicalize().map_err(|_| "File tidak ditemukan")?;

    if !canon_file.starts_with(&canon_root) {
        return Err("Akses di luar TFTP root ditolak");
    }
    if !canon_file.is_file() {
        return Err("Target bukan file reguler");
    }

    Ok(canon_file)
}

#[derive(Debug, Clone)]
struct RrqRequest {
    filename: String,
    mode: String,
    options: Vec<(String, String)>,
}

fn parse_rrq(buf: &[u8]) -> Option<RrqRequest> {
    if buf.len() < 4 {
        return None;
    }
    let op = u16::from_be_bytes([buf[0], buf[1]]);
    if op != OP_RRQ {
        return None;
    }

    let mut parts = Vec::new();
    let mut start = 2;
    for (idx, &b) in buf[2..].iter().enumerate() {
        if b == 0 {
            let s = String::from_utf8_lossy(&buf[start..2 + idx]).to_string();
            parts.push(s);
            start = 2 + idx + 1;
        }
    }
    if parts.len() < 2 {
        return None;
    }

    let filename = parts[0].clone();
    let mode = parts[1].to_ascii_lowercase();
    let mut options = Vec::new();
    let mut i = 2;
    while i + 1 < parts.len() {
        options.push((parts[i].to_ascii_lowercase(), parts[i + 1].clone()));
        i += 2;
    }

    Some(RrqRequest {
        filename,
        mode,
        options,
    })
}

fn build_error_packet(code: u16, msg: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + msg.len());
    out.extend_from_slice(&OP_ERROR.to_be_bytes());
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(msg.as_bytes());
    out.push(0);
    out
}

fn build_oack_packet(opts: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&OP_OACK.to_be_bytes());
    for (k, v) in opts {
        out.extend_from_slice(k.as_bytes());
        out.push(0);
        out.extend_from_slice(v.as_bytes());
        out.push(0);
    }
    out
}

fn build_data_packet(block: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&OP_DATA.to_be_bytes());
    out.extend_from_slice(&block.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

async fn handle_rrq(
    req: RrqRequest,
    client_addr: SocketAddr,
    root: PathBuf,
    metrics: Arc<TftpMetrics>,
    echo_stdout: bool,
) {
    metrics.requests_total.fetch_add(1, Ordering::Relaxed);
    metrics.active_transfers.fetch_add(1, Ordering::Relaxed);

    let transfer_sock = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(e) => {
            logger::warn(&format!("TFTP bind ephemeral port gagal: {}", e), echo_stdout);
            metrics.active_transfers.fetch_sub(1, Ordering::Relaxed);
            metrics.failed_transfers.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };

    if req.mode != "octet" && req.mode != "netascii" {
        let err = build_error_packet(ERR_NOT_DEFINED, "Mode tidak didukung (gunakan octet/netascii)");
        let _ = transfer_sock.send_to(&err, client_addr).await;
        metrics.active_transfers.fetch_sub(1, Ordering::Relaxed);
        metrics.failed_transfers.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let file_path = match resolve_safe_path(&root, &req.filename) {
        Ok(p) => p,
        Err(msg) => {
            let code = if msg == "File tidak ditemukan" {
                ERR_FILE_NOT_FOUND
            } else {
                ERR_ACCESS_VIOLATION
            };
            let err = build_error_packet(code, msg);
            let _ = transfer_sock.send_to(&err, client_addr).await;
            logger::warn(
                &format!("TFTP tolak '{}' dari {}: {}", req.filename, client_addr, msg),
                echo_stdout,
            );
            metrics.active_transfers.fetch_sub(1, Ordering::Relaxed);
            metrics.failed_transfers.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };

    let data = match tokio::fs::read(&file_path).await {
        Ok(d) => d,
        Err(e) => {
            let err = build_error_packet(ERR_NOT_DEFINED, &format!("Gagal baca file: {}", e));
            let _ = transfer_sock.send_to(&err, client_addr).await;
            metrics.active_transfers.fetch_sub(1, Ordering::Relaxed);
            metrics.failed_transfers.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };

    let mut blksize = DEFAULT_BLKSIZE;
    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    let mut windowsize = DEFAULT_WINDOWSIZE;
    let mut oack_opts = Vec::new();

    for (k, v) in &req.options {
        match k.as_str() {
            "blksize" => {
                if let Ok(n) = v.parse::<usize>() {
                    let clamped = n.clamp(8, 65_464);
                    blksize = clamped;
                    oack_opts.push(("blksize".to_string(), clamped.to_string()));
                }
            }
            "tsize" => {
                oack_opts.push(("tsize".to_string(), data.len().to_string()));
            }
            "timeout" => {
                if let Ok(n) = v.parse::<u64>() {
                    let clamped = n.clamp(1, 255);
                    timeout_secs = clamped;
                    oack_opts.push(("timeout".to_string(), clamped.to_string()));
                }
            }
            "windowsize" => {
                if let Ok(n) = v.parse::<usize>() {
                    let clamped = n.clamp(1, 64);
                    windowsize = clamped;
                    oack_opts.push(("windowsize".to_string(), clamped.to_string()));
                }
            }
            _ => {}
        }
    }

    let timeout = Duration::from_secs(timeout_secs);
    let mut ack_buf = [0u8; 512];

    // RFC 2347: if any option was negotiated, send OACK and wait for ACK(0).
    if !oack_opts.is_empty() {
        let oack = build_oack_packet(&oack_opts);
        let mut acked = false;
        for _ in 0..MAX_RETRIES {
            if transfer_sock.send_to(&oack, client_addr).await.is_err() {
                break;
            }
            match tokio::time::timeout(timeout, transfer_sock.recv_from(&mut ack_buf)).await {
                Ok(Ok((n, from))) if from == client_addr && n >= 4 => {
                    let op = u16::from_be_bytes([ack_buf[0], ack_buf[1]]);
                    let block = u16::from_be_bytes([ack_buf[2], ack_buf[3]]);
                    if op == OP_ACK && block == 0 {
                        acked = true;
                        break;
                    } else if op == OP_ERROR {
                        break;
                    }
                }
                _ => {}
            }
        }
        if !acked {
            metrics.active_transfers.fetch_sub(1, Ordering::Relaxed);
            metrics.failed_transfers.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }

    // Total blocks = floor(len / blksize) + 1 (always ends with a packet shorter than blksize).
    let total_blocks = (data.len() / blksize) + 1;
    let mut next_block_idx: usize = 0;
    let mut sent_ok = true;

    while next_block_idx < total_blocks {
        let win_end = (next_block_idx + windowsize).min(total_blocks);
        let expected_last_block = ((win_end) as u32 & 0xFFFF) as u16;
        let mut window_acked = false;

        for _ in 0..MAX_RETRIES {
            for idx in next_block_idx..win_end {
                let start = idx * blksize;
                let end = (start + blksize).min(data.len());
                let payload = if start < data.len() {
                    &data[start..end]
                } else {
                    &[]
                };
                let block_num = ((idx + 1) as u32 & 0xFFFF) as u16;
                let pkt = build_data_packet(block_num, payload);
                if transfer_sock.send_to(&pkt, client_addr).await.is_err() {
                    sent_ok = false;
                    break;
                }
            }
            if !sent_ok {
                break;
            }

            // Wait for ACK covering the last block in this window (or advance partially).
            loop {
                match tokio::time::timeout(timeout, transfer_sock.recv_from(&mut ack_buf)).await {
                    Ok(Ok((n, from))) if from == client_addr && n >= 4 => {
                        let op = u16::from_be_bytes([ack_buf[0], ack_buf[1]]);
                        let ack_block = u16::from_be_bytes([ack_buf[2], ack_buf[3]]);
                        if op == OP_ERROR {
                            sent_ok = false;
                            break;
                        }
                        if op == OP_ACK {
                            if ack_block == expected_last_block {
                                next_block_idx = win_end;
                                window_acked = true;
                                break;
                            }
                            // Check if ACK advances inside current window
                            let base_block = ((next_block_idx + 1) as u32 & 0xFFFF) as u16;
                            let delta = ack_block.wrapping_sub(base_block) as usize;
                            let win_len = win_end - next_block_idx;
                            if delta < win_len {
                                next_block_idx += delta + 1;
                                if next_block_idx == win_end {
                                    window_acked = true;
                                    break;
                                }
                            }
                        }
                    }
                    _ => break,
                }
            }

            if !sent_ok || window_acked {
                break;
            }
        }

        if !sent_ok || !window_acked {
            sent_ok = false;
            break;
        }
    }

    metrics.active_transfers.fetch_sub(1, Ordering::Relaxed);
    if sent_ok {
        metrics.completed_transfers.fetch_add(1, Ordering::Relaxed);
        metrics
            .bytes_sent
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        logger::info(
            &format!(
                "TFTP OK: '{}' ({} bytes, blksize={}, windowsize={}) -> {}",
                req.filename,
                data.len(),
                blksize,
                windowsize,
                client_addr
            ),
            echo_stdout,
        );
    } else {
        metrics.failed_transfers.fetch_add(1, Ordering::Relaxed);
        logger::warn(
            &format!("TFTP GAGAL/TIMEOUT: '{}' -> {}", req.filename, client_addr),
            echo_stdout,
        );
    }
}

pub async fn run_tftp_server(
    config: Arc<ServerConfig>,
    metrics: Arc<TftpMetrics>,
    mut shutdown_rx: watch::Receiver<bool>,
    echo_stdout: bool,
) -> Result<(), String> {
    ensure_tftp_root(&config.tftp_root)?;
    let root = PathBuf::from(&config.tftp_root);

    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.tftp_port);
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| format!("Gagal bind TFTP socket UDP {}: {}", bind_addr, e))?;

    logger::info(
        &format!("TFTP server aktif di UDP {} (root={})", bind_addr, config.tftp_root),
        echo_stdout,
    );

    let mut buf = vec![0u8; 2048];
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    logger::info("TFTP server menerima sinyal shutdown.", echo_stdout);
                    break;
                }
            }
            res = socket.recv_from(&mut buf) => {
                match res {
                    Ok((len, src)) => {
                        if let Some(req) = parse_rrq(&buf[..len]) {
                            let r = root.clone();
                            let m = Arc::clone(&metrics);
                            tokio::spawn(async move {
                                handle_rrq(req, src, r, m, echo_stdout).await;
                            });
                        }
                    }
                    Err(e) => {
                        logger::warn(&format!("TFTP recv_from error: {}", e), echo_stdout);
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_rrq_packet(filename: &str, mode: &str, opts: &[(&str, &str)]) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&OP_RRQ.to_be_bytes());
        p.extend_from_slice(filename.as_bytes());
        p.push(0);
        p.extend_from_slice(mode.as_bytes());
        p.push(0);
        for (k, v) in opts {
            p.extend_from_slice(k.as_bytes());
            p.push(0);
            p.extend_from_slice(v.as_bytes());
            p.push(0);
        }
        p
    }

    async fn client_download(
        server_addr: SocketAddr,
        filename: &str,
        opts: &[(&str, &str)],
    ) -> Result<Vec<u8>, u16> {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let rrq = build_rrq_packet(filename, "octet", opts);
        sock.send_to(&rrq, server_addr).await.unwrap();

        let mut buf = vec![0u8; 65_536];
        let mut out = Vec::new();
        let mut blksize = 512usize;
        let mut expected_block = 1u16;

        loop {
            let (n, peer) = tokio::time::timeout(Duration::from_secs(5), sock.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            let op = u16::from_be_bytes([buf[0], buf[1]]);
            match op {
                OP_OACK => {
                    let s = &buf[2..n];
                    let parts: Vec<&[u8]> = s.split(|&b| b == 0).filter(|x| !x.is_empty()).collect();
                    let mut i = 0;
                    while i + 1 < parts.len() {
                        if parts[i] == b"blksize" {
                            blksize = String::from_utf8_lossy(parts[i + 1]).parse().unwrap();
                        }
                        i += 2;
                    }
                    let ack = [0, OP_ACK as u8, 0, 0];
                    sock.send_to(&ack, peer).await.unwrap();
                }
                OP_DATA => {
                    let block = u16::from_be_bytes([buf[2], buf[3]]);
                    let payload = &buf[4..n];
                    if block == expected_block {
                        out.extend_from_slice(payload);
                        expected_block = expected_block.wrapping_add(1);
                    }
                    let ack = [0, OP_ACK as u8, (block >> 8) as u8, (block & 0xFF) as u8];
                    sock.send_to(&ack, peer).await.unwrap();
                    if payload.len() < blksize {
                        return Ok(out);
                    }
                }
                OP_ERROR => {
                    let code = u16::from_be_bytes([buf[2], buf[3]]);
                    return Err(code);
                }
                _ => panic!("unexpected opcode {}", op),
            }
        }
    }

    #[tokio::test]
    async fn tftp_options_traversal_and_60_concurrent() {
        let tmp = std::env::temp_dir().join(format!("arwan-tftp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let expected: Vec<u8> = (0..65_536usize).map(|i| (i % 251) as u8).collect();
        fs::write(tmp.join("test.bin"), &expected).unwrap();

        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let metrics = Arc::new(TftpMetrics::default());
        let root = tmp.clone();
        let m = Arc::clone(&metrics);
        let server_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            while let Ok((n, src)) = sock.recv_from(&mut buf).await {
                if let Some(req) = parse_rrq(&buf[..n]) {
                    let r = root.clone();
                    let mm = Arc::clone(&m);
                    tokio::spawn(async move {
                        handle_rrq(req, src, r, mm, false).await;
                    });
                }
            }
        });

        // 1. Standard 512-byte download
        assert_eq!(client_download(addr, "test.bin", &[]).await.unwrap(), expected);

        // 2. blksize=1468 + tsize=0 + windowsize=8
        assert_eq!(
            client_download(
                addr,
                "test.bin",
                &[("blksize", "1468"), ("tsize", "0"), ("windowsize", "8")]
            )
            .await
            .unwrap(),
            expected
        );

        // 3. Path traversal blocked
        assert!(client_download(addr, "..\\..\\Windows\\win.ini", &[]).await.is_err());

        // 4. 60 concurrent downloads
        let mut handles = Vec::new();
        for _ in 0..60 {
            let exp = expected.clone();
            handles.push(tokio::spawn(async move {
                let got = client_download(
                    addr,
                    "test.bin",
                    &[("blksize", "1468"), ("windowsize", "4")],
                )
                .await
                .unwrap();
                assert_eq!(got, exp);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        server_task.abort();
        let _ = fs::remove_dir_all(&tmp);
    }
}
