//! Pure-Rust iSCSI Target (RFC 7143) on TCP 3260.
//!
//! Exports multi-LUN per target IQN:
//!   LUN 0 -> Master image (read-only by default; writable only in client Super Mode)
//!   LUN 1 -> Per-client volatile write-back scratch volume (read/write, cleared on session reset)
//!
//! Tested directly against Microsoft Windows iSCSI Initiator (`MSiSCSI` / `iscsicli`).

use crate::logger;
use crate::writeback::{
    MasterReadCache, SuperModeLock, VolatileWritebackVolume, WritebackMetrics, MASTER_CACHE_BLOCK,
};
use arwan_shared::{ImageInfo, ServerConfig, IMAGES_FILE};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Mutex};

const BHS_LEN: usize = 48;
const BLOCK_SIZE: u64 = 512;
const DEFAULT_TEST_IMAGE_MB: u64 = 64;
const NEGOTIATED_MAX_RECV_DATA: usize = 262_144; // 256 KiB

// iSCSI Request Opcodes (I->T)
const OP_NOP_OUT: u8 = 0x00;
const OP_SCSI_CMD: u8 = 0x01;
const OP_TASK_MGMT: u8 = 0x02;
const OP_LOGIN_REQ: u8 = 0x03;
const OP_TEXT_REQ: u8 = 0x04;
const OP_DATA_OUT: u8 = 0x05;
const OP_LOGOUT_REQ: u8 = 0x06;

// iSCSI Response Opcodes (T->I)
const OP_NOP_IN: u8 = 0x20;
const OP_SCSI_RESP: u8 = 0x21;
const OP_TASK_MGMT_RESP: u8 = 0x22;
const OP_LOGIN_RESP: u8 = 0x23;
const OP_TEXT_RESP: u8 = 0x24;
const OP_DATA_IN: u8 = 0x25;
const OP_LOGOUT_RESP: u8 = 0x26;
const OP_R2T: u8 = 0x31;

// SCSI Status
const SCSI_GOOD: u8 = 0x00;
const SCSI_CHECK_CONDITION: u8 = 0x02;

#[derive(Default)]
pub struct IscsiMetrics {
    pub active_sessions: AtomicU64,
    pub total_logins: AtomicU64,
    pub reads_total: AtomicU64,
    pub writes_total: AtomicU64,
    pub bytes_read: AtomicU64,
    pub bytes_written: AtomicU64,
    pub errors: AtomicU64,
}

pub struct IscsiTargetContext {
    pub config: Arc<ServerConfig>,
    pub server_ip: Ipv4Addr,
    pub master_image_path: PathBuf,
    pub writeback_dir: PathBuf,
    pub default_iqn: String,
    pub metrics: Arc<IscsiMetrics>,
    pub wb_metrics: Arc<WritebackMetrics>,
    pub master_cache: Arc<Mutex<MasterReadCache>>,
    pub super_lock: Arc<SuperModeLock>,
    pub next_tsih: AtomicU32,
    pub echo_stdout: bool,
}

#[derive(Debug, Clone)]
struct Pdu {
    opcode: u8,
    bhs: [u8; BHS_LEN],
    data: Vec<u8>,
}

fn padded_len(n: usize) -> usize {
    (n + 3) & !3
}

fn data_seg_len(bhs: &[u8; BHS_LEN]) -> usize {
    ((bhs[5] as usize) << 16) | ((bhs[6] as usize) << 8) | (bhs[7] as usize)
}

fn set_data_seg_len(bhs: &mut [u8; BHS_LEN], len: usize) {
    bhs[5] = ((len >> 16) & 0xFF) as u8;
    bhs[6] = ((len >> 8) & 0xFF) as u8;
    bhs[7] = (len & 0xFF) as u8;
}

fn extract_lun(bhs: &[u8; BHS_LEN]) -> u16 {
    // Standard single-level LUN addressing (bytes 8..10)
    u16::from_be_bytes([bhs[8], bhs[9]]) & 0x3FFF
}

async fn read_pdu(stream: &mut TcpStream) -> std::io::Result<Pdu> {
    let mut bhs = [0u8; BHS_LEN];
    stream.read_exact(&mut bhs).await?;
    let dlen = data_seg_len(&bhs);
    if dlen > 16 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "iSCSI data segment terlalu besar",
        ));
    }
    let plen = padded_len(dlen);
    let mut buf = vec![0u8; plen];
    if plen > 0 {
        stream.read_exact(&mut buf).await?;
    }
    buf.truncate(dlen);
    Ok(Pdu {
        opcode: bhs[0] & 0x3F,
        bhs,
        data: buf,
    })
}

async fn write_pdu(stream: &mut TcpStream, bhs: &mut [u8; BHS_LEN], data: &[u8]) -> std::io::Result<()> {
    set_data_seg_len(bhs, data.len());
    stream.write_all(bhs).await?;
    if !data.is_empty() {
        stream.write_all(data).await?;
        let pad = padded_len(data.len()) - data.len();
        if pad > 0 {
            let zeros = [0u8; 4];
            stream.write_all(&zeros[..pad]).await?;
        }
    }
    stream.flush().await
}

fn parse_kv_params(data: &[u8]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for entry in data.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(entry) {
            if let Some((k, v)) = s.split_once('=') {
                map.insert(k.to_string(), v.to_string());
            }
        }
    }
    map
}

fn encode_kv_params(pairs: &[(&str, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (k, v) in pairs {
        out.extend_from_slice(k.as_bytes());
        out.push(b'=');
        out.extend_from_slice(v.as_bytes());
        out.push(0);
    }
    out
}

const ONE_GIB: u64 = 1024 * 1024 * 1024;

/// Ensures required storage directories exist and resolves the LUN 0 master image
/// strictly from `images.json` (with explicit dev-mode fallback when `ARWAN_DEV_MODE=1`).
pub fn resolve_master_image(
    cfg: &ServerConfig,
    images_json_path: &Path,
    dev_mode: bool,
) -> Result<(PathBuf, &'static str, Vec<String>), String> {
    let images_dir = Path::new(&cfg.images_dir);
    let wb_dir = Path::new(&cfg.writeback_dir);
    let shared_dir = Path::new(&cfg.shared_folder_dir);

    for d in [images_dir, wb_dir, shared_dir] {
        if !d.exists() {
            fs::create_dir_all(d)
                .map_err(|e| format!("Failed to create directory {}: {}", d.display(), e))?;
        }
    }

    let mut warnings = Vec::new();
    let active_entry: Option<ImageInfo> = if images_json_path.is_file() {
        fs::read_to_string(images_json_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<ImageInfo>>(&raw).ok())
            .and_then(|list| list.into_iter().find(|img| img.active))
    } else {
        None
    };

    if let Some(img) = active_entry {
        let path = PathBuf::from(&img.file_path);
        if !path.is_file() {
            return Err(format!("[ERROR] Active image not found: {}", path.display()));
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "wim" || ext == "vhdx" {
            return Err(
                "[ERROR] Active image must be flat .raw. Convert first (see runbook 'Master image format')."
                    .to_string(),
            );
        }

        let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if size_bytes < ONE_GIB {
            warnings.push(
                "[WARN] Active image < 1 GB (possible test file). Verify in Console -> Images."
                    .to_string(),
            );
        }

        return Ok((path, "images.json", warnings));
    }

    if dev_mode {
        let test_img = images_dir.join("arwan-master-test.raw");
        if !test_img.exists() {
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&test_img)
                .map_err(|e| format!("Failed to create master test image: {}", e))?;
            f.set_len(DEFAULT_TEST_IMAGE_MB * 1024 * 1024)
                .map_err(|e| format!("Failed to size master test image: {}", e))?;
        }
        warnings.push(
            "[WARN] No active image in images.json; ARWAN_DEV_MODE=1 fallback to arwan-master-test.raw."
                .to_string(),
        );
        return Ok((test_img, "fallback", warnings));
    }

    Err(
        "[CRITICAL] No active master image. Set one in Console -> Images -> Set Active."
            .to_string(),
    )
}

#[allow(dead_code)]
pub fn ensure_storage_layout(cfg: &ServerConfig) -> Result<PathBuf, String> {
    let dev_mode = std::env::var("ARWAN_DEV_MODE")
        .map(|v| v.trim() == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let (path, _source, _warnings) =
        resolve_master_image(cfg, Path::new(IMAGES_FILE), dev_mode)?;
    Ok(path)
}

enum LunStorage {
    File(std::fs::File),
    Volatile(VolatileWritebackVolume),
}

struct LunBacking {
    storage: LunStorage,
    size_bytes: u64,
    read_only: bool,
    serial: String,
    vendor_id: &'static str,
    product_id: &'static str,
    master_cache: Option<Arc<Mutex<MasterReadCache>>>,
}

impl LunBacking {
    fn open_master(
        path: &Path,
        read_only: bool,
        master_cache: Option<Arc<Mutex<MasterReadCache>>>,
    ) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(!read_only)
            .open(path)
            .map_err(|e| format!("Gagal membuka master image {}: {}", path.display(), e))?;
        let size_bytes = file
            .metadata()
            .map_err(|e| format!("Gagal membaca ukuran master image: {}", e))?
            .len();
        Ok(Self {
            storage: LunStorage::File(file),
            size_bytes,
            read_only,
            serial: "ARWAN-MASTER-LUN0".to_string(),
            vendor_id: "ARWAN   ",
            product_id: "MASTER IMAGE    ",
            master_cache,
        })
    }

    fn open_volatile_writeback(vol: VolatileWritebackVolume) -> Self {
        let size_bytes = vol.size_bytes();
        Self {
            storage: LunStorage::Volatile(vol),
            size_bytes,
            read_only: false,
            serial: "ARWAN-WB-LUN1".to_string(),
            vendor_id: "ARWAN   ",
            product_id: "WRITEBACK VOL   ",
            master_cache: None,
        }
    }

    fn open_game_disk(path: &Path, lun_id: u16, label: &str) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(false)
            .open(path)
            .map_err(|e| format!("Gagal membuka Game Disk '{}' ({}): {}", label, path.display(), e))?;
        let size_bytes = file
            .metadata()
            .map_err(|e| format!("Gagal membaca ukuran Game Disk '{}': {}", label, e))?
            .len();
        Ok(Self {
            storage: LunStorage::File(file),
            size_bytes,
            read_only: true,
            serial: format!("ARWAN-GAME-LUN{}", lun_id),
            vendor_id: "ARWAN   ",
            product_id: "GAME DISK RO    ",
            master_cache: None,
        })
    }

    async fn read_blocks(&mut self, lba: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let offset = lba.saturating_mul(BLOCK_SIZE);
        match &mut self.storage {
            LunStorage::Volatile(vol) => vol.read_range(offset, len),
            LunStorage::File(file) => {
                let mut buf = vec![0u8; len];
                if offset >= self.size_bytes {
                    return Ok(buf);
                }
                let max_read = (self.size_bytes - offset).min(len as u64) as usize;

                // Use shared MasterReadCache for read-only LUN 0 aligned 64 KiB blocks
                if self.read_only {
                    if let Some(cache_arc) = self.master_cache.clone() {
                        let mut pos = 0usize;
                        while pos < max_read {
                            let cur = offset + (pos as u64);
                            let blk_idx = cur / (MASTER_CACHE_BLOCK as u64);
                            let blk_off = (cur % (MASTER_CACHE_BLOCK as u64)) as usize;
                            let take = (MASTER_CACHE_BLOCK - blk_off).min(max_read - pos);

                            let cached = {
                                let cache = cache_arc.lock().await;
                                cache.get(blk_idx)
                            };
                            let block_data = match cached {
                                Some(b) => b,
                                None => {
                                    let base = blk_idx * (MASTER_CACHE_BLOCK as u64);
                                    let mut raw = vec![0u8; MASTER_CACHE_BLOCK];
                                    let avail = (self.size_bytes.saturating_sub(base))
                                        .min(MASTER_CACHE_BLOCK as u64)
                                        as usize;
                                    if avail > 0 {
                                        file.seek(SeekFrom::Start(base))?;
                                        file.read_exact(&mut raw[..avail])?;
                                    }
                                    let arc: Arc<[u8]> = Arc::from(raw.into_boxed_slice());
                                    let mut cache = cache_arc.lock().await;
                                    cache.insert(blk_idx, Arc::clone(&arc));
                                    arc
                                }
                            };
                            buf[pos..pos + take].copy_from_slice(&block_data[blk_off..blk_off + take]);
                            pos += take;
                        }
                        return Ok(buf);
                    }
                }

                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(&mut buf[..max_read])?;
                Ok(buf)
            }
        }
    }

    fn write_blocks(&mut self, lba: u64, data: &[u8]) -> std::io::Result<()> {
        if self.read_only {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "LUN is read-only",
            ));
        }
        let offset = lba.saturating_mul(BLOCK_SIZE);
        match &mut self.storage {
            LunStorage::Volatile(vol) => vol.write_range(offset, data),
            LunStorage::File(file) => {
                if offset + (data.len() as u64) > self.size_bytes {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "Write exceeds LUN capacity",
                    ));
                }
                file.seek(SeekFrom::Start(offset))?;
                file.write_all(data)?;
                Ok(())
            }
        }
    }
}

fn build_sense_data(sense_key: u8, asc: u8, ascq: u8) -> Vec<u8> {
    let mut s = vec![0u8; 18];
    s[0] = 0x70; // Current error, fixed format
    s[2] = sense_key;
    s[7] = 10; // Additional sense length
    s[12] = asc;
    s[13] = ascq;
    s
}

fn build_scsi_response_data(sense: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + sense.len());
    out.extend_from_slice(&(sense.len() as u16).to_be_bytes());
    out.extend_from_slice(sense);
    out
}

fn build_inquiry(lun: &LunBacking, cdb: &[u8]) -> Result<Vec<u8>, (u8, u8, u8)> {
    let evpd = (cdb[1] & 0x01) != 0;
    let page_code = cdb[2];

    if !evpd {
        let mut resp = vec![0u8; 36];
        resp[0] = 0x00; // Direct-access block device (disk)
        resp[2] = 0x05; // SPC-3
        resp[3] = 0x02; // Response data format
        resp[4] = 31; // Additional length
        resp[8..16].copy_from_slice(lun.vendor_id.as_bytes());
        resp[16..32].copy_from_slice(lun.product_id.as_bytes());
        resp[32..36].copy_from_slice(b"0100");
        return Ok(resp);
    }

    match page_code {
        0x00 => Ok(vec![0x00, 0x00, 0x00, 0x03, 0x00, 0x80, 0x83]),
        0x80 => {
            let ser = lun.serial.as_bytes();
            let mut resp = Vec::with_capacity(4 + ser.len());
            resp.extend_from_slice(&[0x00, 0x80, 0x00, ser.len() as u8]);
            resp.extend_from_slice(ser);
            Ok(resp)
        }
        0x83 => {
            let ident = format!("ARWAN   {:<20}", lun.serial);
            let id_bytes = ident.as_bytes();
            let desc_len = id_bytes.len();
            let page_len = 4 + desc_len;
            let mut resp = Vec::with_capacity(4 + page_len);
            resp.extend_from_slice(&[0x00, 0x83, (page_len >> 8) as u8, (page_len & 0xFF) as u8]);
            // T10 vendor ID descriptor (ASCII)
            resp.extend_from_slice(&[0x02, 0x01, 0x00, desc_len as u8]);
            resp.extend_from_slice(id_bytes);
            Ok(resp)
        }
        _ => Err((0x05, 0x24, 0x00)), // Invalid field in CDB
    }
}

struct SessionState {
    isid: [u8; 6],
    tsih: u16,
    stat_sn: u32,
    exp_cmd_sn: u32,
    max_cmd_sn: u32,
    is_discovery: bool,
    initiator_name: String,
    target_name: String,
    max_recv_data_seg_len: usize,
    luns: HashMap<u16, Arc<Mutex<LunBacking>>>,
    holds_super_lock: bool,
}

impl SessionState {
    fn next_stat_sn(&mut self) -> u32 {
        let s = self.stat_sn;
        self.stat_sn = self.stat_sn.wrapping_add(1);
        s
    }

    fn bump_cmd_sn(&mut self, cmd_sn: u32, immediate: bool) {
        if !immediate && cmd_sn >= self.exp_cmd_sn {
            self.exp_cmd_sn = cmd_sn.wrapping_add(1);
            self.max_cmd_sn = self.exp_cmd_sn.wrapping_add(64);
        }
    }
}

fn fill_common_resp_bhs(bhs: &mut [u8; BHS_LEN], opcode: u8, itt: &[u8], stat_sn: u32, exp_cmd_sn: u32, max_cmd_sn: u32) {
    bhs[0] = opcode;
    bhs[1] = 0x80; // Final bit
    bhs[16..20].copy_from_slice(itt);
    bhs[24..28].copy_from_slice(&stat_sn.to_be_bytes());
    bhs[28..32].copy_from_slice(&exp_cmd_sn.to_be_bytes());
    bhs[32..36].copy_from_slice(&max_cmd_sn.to_be_bytes());
}

async fn send_scsi_data_in(
    stream: &mut TcpStream,
    session: &mut SessionState,
    itt: &[u8],
    payload: &[u8],
    expected_len: u32,
) -> std::io::Result<()> {
    let total_len = payload.len().min(expected_len as usize);
    let data = &payload[..total_len];
    let chunk_size = session.max_recv_data_seg_len.clamp(512, NEGOTIATED_MAX_RECV_DATA);

    let mut offset = 0usize;
    let mut data_sn = 0u32;

    if data.is_empty() {
        let mut bhs = [0u8; BHS_LEN];
        let stat_sn = session.next_stat_sn();
        bhs[0] = OP_SCSI_RESP;
        bhs[1] = 0x80;
        bhs[3] = SCSI_GOOD;
        bhs[16..20].copy_from_slice(itt);
        bhs[24..28].copy_from_slice(&stat_sn.to_be_bytes());
        bhs[28..32].copy_from_slice(&session.exp_cmd_sn.to_be_bytes());
        bhs[32..36].copy_from_slice(&session.max_cmd_sn.to_be_bytes());
        if (expected_len as usize) > 0 {
            bhs[1] |= 0x02; // Underflow
            bhs[44..48].copy_from_slice(&expected_len.to_be_bytes());
        }
        return write_pdu(stream, &mut bhs, &[]).await;
    }

    while offset < data.len() {
        let end = (offset + chunk_size).min(data.len());
        let is_last = end == data.len();
        let mut bhs = [0u8; BHS_LEN];
        bhs[0] = OP_DATA_IN;
        bhs[1] = if is_last { 0x81 } else { 0x00 }; // F=1 and S=1 on final PDU
        bhs[3] = SCSI_GOOD;
        bhs[16..20].copy_from_slice(itt);
        bhs[20..24].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes()); // Target Transfer Tag
        let stat_sn = if is_last {
            session.next_stat_sn()
        } else {
            session.stat_sn
        };
        bhs[24..28].copy_from_slice(&stat_sn.to_be_bytes());
        bhs[28..32].copy_from_slice(&session.exp_cmd_sn.to_be_bytes());
        bhs[32..36].copy_from_slice(&session.max_cmd_sn.to_be_bytes());
        bhs[36..40].copy_from_slice(&data_sn.to_be_bytes());
        bhs[40..44].copy_from_slice(&(offset as u32).to_be_bytes());

        if is_last && (payload.len() < expected_len as usize) {
            bhs[1] |= 0x02; // Underflow
            let res = expected_len - (data.len() as u32);
            bhs[44..48].copy_from_slice(&res.to_be_bytes());
        }

        write_pdu(stream, &mut bhs, &data[offset..end]).await?;
        offset = end;
        data_sn = data_sn.wrapping_add(1);
    }

    Ok(())
}

async fn send_scsi_status(
    stream: &mut TcpStream,
    session: &mut SessionState,
    itt: &[u8],
    status: u8,
    sense: Option<(u8, u8, u8)>,
) -> std::io::Result<()> {
    let mut bhs = [0u8; BHS_LEN];
    let stat_sn = session.next_stat_sn();
    fill_common_resp_bhs(&mut bhs, OP_SCSI_RESP, itt, stat_sn, session.exp_cmd_sn, session.max_cmd_sn);
    bhs[3] = status;
    let data = if let Some((sk, asc, ascq)) = sense {
        build_scsi_response_data(&build_sense_data(sk, asc, ascq))
    } else {
        Vec::new()
    };
    write_pdu(stream, &mut bhs, &data).await
}

async fn receive_write_data(
    stream: &mut TcpStream,
    session: &mut SessionState,
    itt: &[u8],
    immediate_data: &[u8],
    total_len: usize,
) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; total_len];
    let copy_imm = immediate_data.len().min(total_len);
    buf[..copy_imm].copy_from_slice(&immediate_data[..copy_imm]);
    let mut received = copy_imm;

    while received < total_len {
        let want = (total_len - received).min(NEGOTIATED_MAX_RECV_DATA);
        let mut r2t = [0u8; BHS_LEN];
        r2t[0] = OP_R2T;
        r2t[1] = 0x80;
        r2t[16..20].copy_from_slice(itt);
        r2t[20..24].copy_from_slice(&1u32.to_be_bytes()); // TTT
        r2t[24..28].copy_from_slice(&session.stat_sn.to_be_bytes());
        r2t[28..32].copy_from_slice(&session.exp_cmd_sn.to_be_bytes());
        r2t[32..36].copy_from_slice(&session.max_cmd_sn.to_be_bytes());
        r2t[36..40].copy_from_slice(&0u32.to_be_bytes()); // R2TSN
        r2t[40..44].copy_from_slice(&(received as u32).to_be_bytes());
        r2t[44..48].copy_from_slice(&(want as u32).to_be_bytes());
        write_pdu(stream, &mut r2t, &[]).await?;

        let mut got_final = false;
        while !got_final && received < total_len {
            let pdu = read_pdu(stream).await?;
            if pdu.opcode != OP_DATA_OUT {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "Expected iSCSI Data-Out",
                ));
            }
            let buf_offset = u32::from_be_bytes([pdu.bhs[40], pdu.bhs[41], pdu.bhs[42], pdu.bhs[43]]) as usize;
            let end = (buf_offset + pdu.data.len()).min(total_len);
            if buf_offset < total_len {
                buf[buf_offset..end].copy_from_slice(&pdu.data[..(end - buf_offset)]);
                received = received.max(end);
            }
            if (pdu.bhs[1] & 0x80) != 0 {
                got_final = true;
            }
        }
    }

    Ok(buf)
}

async fn handle_session(mut stream: TcpStream, ctx: Arc<IscsiTargetContext>, peer: std::net::SocketAddr) {
    let _ = stream.set_nodelay(true);
    ctx.metrics.active_sessions.fetch_add(1, Ordering::Relaxed);

    let mut session = SessionState {
        isid: [0u8; 6],
        tsih: 0,
        stat_sn: 0,
        exp_cmd_sn: 0,
        max_cmd_sn: 64,
        is_discovery: false,
        initiator_name: String::new(),
        target_name: String::new(),
        max_recv_data_seg_len: 65_536,
        luns: HashMap::new(),
        holds_super_lock: false,
    };

    let mut full_feature = false;

    loop {
        let pdu = match read_pdu(&mut stream).await {
            Ok(p) => p,
            Err(_) => break,
        };

        let immediate = (pdu.bhs[0] & 0x40) != 0;
        let cmd_sn = u32::from_be_bytes([pdu.bhs[24], pdu.bhs[25], pdu.bhs[26], pdu.bhs[27]]);
        let itt = pdu.bhs[16..20].to_vec();

        if pdu.opcode == OP_LOGIN_REQ && !full_feature {
            let transit = (pdu.bhs[1] & 0x80) != 0;
            let csg = (pdu.bhs[1] >> 2) & 0x03;
            let nsg = pdu.bhs[1] & 0x03;
            session.isid.copy_from_slice(&pdu.bhs[8..14]);
            session.exp_cmd_sn = cmd_sn.wrapping_add(1);
            session.max_cmd_sn = session.exp_cmd_sn.wrapping_add(64);

            let params = parse_kv_params(&pdu.data);
            if let Some(st) = params.get("SessionType") {
                session.is_discovery = st == "Discovery";
            }
            if let Some(iname) = params.get("InitiatorName") {
                session.initiator_name = iname.clone();
            }
            if let Some(tname) = params.get("TargetName") {
                session.target_name = tname.clone();
            }
            if let Some(mrdsl) = params.get("MaxRecvDataSegmentLength") {
                if let Ok(v) = mrdsl.parse::<usize>() {
                    session.max_recv_data_seg_len = v.clamp(512, NEGOTIATED_MAX_RECV_DATA);
                }
            }

            let mut resp_pairs: Vec<(&str, String)> = Vec::new();
            if csg == 0 {
                if params.contains_key("AuthMethod") {
                    resp_pairs.push(("AuthMethod", "None".to_string()));
                }
            }
            if csg == 1 || nsg == 3 {
                for (k, v) in [
                    ("HeaderDigest", "None"),
                    ("DataDigest", "None"),
                    ("DefaultTime2Wait", "2"),
                    ("DefaultTime2Retain", "20"),
                    ("MaxConnections", "1"),
                    ("InitialR2T", "Yes"),
                    ("ImmediateData", "Yes"),
                    ("DataPDUInOrder", "Yes"),
                    ("DataSequenceInOrder", "Yes"),
                    ("ErrorRecoveryLevel", "0"),
                    ("MaxBurstLength", "262144"),
                    ("FirstBurstLength", "65536"),
                    ("MaxOutstandingR2T", "1"),
                    ("MaxRecvDataSegmentLength", "262144"),
                ] {
                    if params.contains_key(k) {
                        resp_pairs.push((k, v.to_string()));
                    }
                }
                if !session.is_discovery {
                    resp_pairs.push(("TargetPortalGroupTag", "1".to_string()));
                }
            }

            let moving_to_ffp = transit && nsg == 3;
            if moving_to_ffp {
                let tsih = (ctx.next_tsih.fetch_add(1, Ordering::Relaxed) & 0xFFFF).max(1) as u16;
                session.tsih = tsih;
                full_feature = true;
                ctx.metrics.total_logins.fetch_add(1, Ordering::Relaxed);

                if !session.is_discovery {
                    // Attach LUN 0 (master read-only with shared RAM read cache)
                    match LunBacking::open_master(
                        &ctx.master_image_path,
                        true,
                        Some(Arc::clone(&ctx.master_cache)),
                    ) {
                        Ok(lun0) => {
                            session.luns.insert(0, Arc::new(Mutex::new(lun0)));
                        }
                        Err(e) => {
                            logger::error(&format!("iSCSI gagal buka LUN 0: {}", e), ctx.echo_stdout);
                            break;
                        }
                    }
                    // Attach LUN 1 (volatile hybrid RAM + dedicated SSD write-back)
                    let tag = format!("{}-tsih{}", peer.ip(), tsih);
                    let wb_size_bytes = ctx.config.writeback_size_mb.max(16) * 1024 * 1024;
                    let ram_budget_bytes = (ctx.config.writeback_ram_cache_mb.max(1) * 1024 * 1024) as usize;
                    match VolatileWritebackVolume::new(
                        &ctx.writeback_dir,
                        &tag,
                        wb_size_bytes,
                        ram_budget_bytes,
                        Arc::clone(&ctx.wb_metrics),
                    ) {
                        Ok(vol) => {
                            let lun1 = LunBacking::open_volatile_writeback(vol);
                            session.luns.insert(1, Arc::new(Mutex::new(lun1)));
                        }
                        Err(e) => {
                            logger::error(&format!("iSCSI gagal buat volatile LUN 1: {}", e), ctx.echo_stdout);
                        }
                    }

                    // Attach unlimited dedicated Game Disk SSDs (read-only) as LUN 2, 3, ...
                    for gd in &ctx.config.game_disks {
                        if !gd.enabled || gd.lun < 2 {
                            continue;
                        }
                        let gp = PathBuf::from(&gd.path);
                        if gp.is_file() {
                            match LunBacking::open_game_disk(&gp, gd.lun, &gd.label) {
                                Ok(lun_g) => {
                                    session.luns.insert(gd.lun, Arc::new(Mutex::new(lun_g)));
                                }
                                Err(e) => {
                                    logger::warn(&e, ctx.echo_stdout);
                                }
                            }
                        } else {
                            logger::warn(
                                &format!(
                                    "Game Disk '{}' (LUN {}) belum menunjuk file RAW valid: {}",
                                    gd.label, gd.lun, gd.path
                                ),
                                ctx.echo_stdout,
                            );
                        }
                    }
                }

                logger::info(
                    &format!(
                        "iSCSI login OK dari {} (type={}, initiator={}, target={}, tsih={}, luns={})",
                        peer,
                        if session.is_discovery { "Discovery" } else { "Normal" },
                        session.initiator_name,
                        session.target_name,
                        tsih,
                        session.luns.len()
                    ),
                    ctx.echo_stdout,
                );
            }

            let resp_data = encode_kv_params(&resp_pairs);
            let mut bhs = [0u8; BHS_LEN];
            bhs[0] = OP_LOGIN_RESP;
            bhs[1] = if transit { 0x80 } else { 0x00 } | (csg << 2) | nsg;
            bhs[8..14].copy_from_slice(&session.isid);
            bhs[14..16].copy_from_slice(&session.tsih.to_be_bytes());
            bhs[16..20].copy_from_slice(&itt);
            let stat_sn = session.next_stat_sn();
            bhs[24..28].copy_from_slice(&stat_sn.to_be_bytes());
            bhs[28..32].copy_from_slice(&session.exp_cmd_sn.to_be_bytes());
            bhs[32..36].copy_from_slice(&session.max_cmd_sn.to_be_bytes());
            // Status-Class=0, Status-Detail=0 (Success)
            if write_pdu(&mut stream, &mut bhs, &resp_data).await.is_err() {
                break;
            }
            continue;
        }

        if pdu.opcode == OP_TEXT_REQ {
            session.bump_cmd_sn(cmd_sn, immediate);
            let params = parse_kv_params(&pdu.data);
            let mut resp_pairs = Vec::new();
            if params.contains_key("SendTargets") {
                resp_pairs.push(("TargetName", ctx.default_iqn.clone()));
                resp_pairs.push((
                    "TargetAddress",
                    format!("{}:{},1", ctx.server_ip, ctx.config.iscsi_port),
                ));
            }
            let resp_data = encode_kv_params(&resp_pairs);
            let mut bhs = [0u8; BHS_LEN];
            let stat_sn = session.next_stat_sn();
            fill_common_resp_bhs(&mut bhs, OP_TEXT_RESP, &itt, stat_sn, session.exp_cmd_sn, session.max_cmd_sn);
            bhs[20..24].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
            if write_pdu(&mut stream, &mut bhs, &resp_data).await.is_err() {
                break;
            }
            continue;
        }

        if pdu.opcode == OP_NOP_OUT {
            session.bump_cmd_sn(cmd_sn, immediate);
            let mut bhs = [0u8; BHS_LEN];
            let stat_sn = session.next_stat_sn();
            fill_common_resp_bhs(&mut bhs, OP_NOP_IN, &itt, stat_sn, session.exp_cmd_sn, session.max_cmd_sn);
            bhs[20..24].copy_from_slice(&0xFFFF_FFFFu32.to_be_bytes());
            if write_pdu(&mut stream, &mut bhs, &pdu.data).await.is_err() {
                break;
            }
            continue;
        }

        if pdu.opcode == OP_LOGOUT_REQ {
            session.bump_cmd_sn(cmd_sn, immediate);
            let mut bhs = [0u8; BHS_LEN];
            let stat_sn = session.next_stat_sn();
            fill_common_resp_bhs(&mut bhs, OP_LOGOUT_RESP, &itt, stat_sn, session.exp_cmd_sn, session.max_cmd_sn);
            let _ = write_pdu(&mut stream, &mut bhs, &[]).await;
            logger::info(&format!("iSCSI logout bersih dari {} (tsih={})", peer, session.tsih), ctx.echo_stdout);
            break;
        }

        if pdu.opcode == OP_TASK_MGMT {
            session.bump_cmd_sn(cmd_sn, immediate);
            let mut bhs = [0u8; BHS_LEN];
            let stat_sn = session.next_stat_sn();
            fill_common_resp_bhs(&mut bhs, OP_TASK_MGMT_RESP, &itt, stat_sn, session.exp_cmd_sn, session.max_cmd_sn);
            bhs[2] = 0x00; // Function complete
            if write_pdu(&mut stream, &mut bhs, &[]).await.is_err() {
                break;
            }
            continue;
        }

        if pdu.opcode == OP_SCSI_CMD {
            session.bump_cmd_sn(cmd_sn, immediate);
            let lun_id = extract_lun(&pdu.bhs);
            let expected_len = u32::from_be_bytes([pdu.bhs[20], pdu.bhs[21], pdu.bhs[22], pdu.bhs[23]]);
            let cdb = &pdu.bhs[32..48];
            let scsi_op = cdb[0];

            // REPORT LUNS works regardless of specific LUN
            if scsi_op == 0xA0 {
                let mut ids: Vec<u16> = session.luns.keys().copied().collect();
                ids.sort_unstable();
                let list_len = (ids.len() * 8) as u32;
                let mut data = Vec::with_capacity(8 + ids.len() * 8);
                data.extend_from_slice(&list_len.to_be_bytes());
                data.extend_from_slice(&0u32.to_be_bytes());
                for id in ids {
                    let mut entry = [0u8; 8];
                    entry[0] = ((id >> 8) & 0x3F) as u8;
                    entry[1] = (id & 0xFF) as u8;
                    data.extend_from_slice(&entry);
                }
                if send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len)
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }

            let Some(lun_arc) = session.luns.get(&lun_id).cloned() else {
                // Unknown LUN
                if send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x05, 0x25, 0x00)))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            };

            let res = match scsi_op {
                0x00 | 0x1B | 0x1E | 0x35 | 0x91 | 0x42 => {
                    // TEST UNIT READY, START STOP, PREVENT ALLOW, SYNCHRONIZE CACHE, UNMAP
                    send_scsi_status(&mut stream, &mut session, &itt, SCSI_GOOD, None).await
                }
                0x03 => {
                    // REQUEST SENSE
                    let sense = build_sense_data(0x00, 0x00, 0x00);
                    send_scsi_data_in(&mut stream, &mut session, &itt, &sense, expected_len).await
                }
                0x12 => {
                    let lun = lun_arc.lock().await;
                    match build_inquiry(&lun, cdb) {
                        Ok(data) => {
                            drop(lun);
                            send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                        }
                        Err(sk) => {
                            drop(lun);
                            send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some(sk)).await
                        }
                    }
                }
                0x25 => {
                    // READ CAPACITY (10)
                    let lun = lun_arc.lock().await;
                    let last_lba = (lun.size_bytes / BLOCK_SIZE).saturating_sub(1);
                    drop(lun);
                    let last_lba_32 = last_lba.min(0xFFFF_FFFF) as u32;
                    let mut data = [0u8; 8];
                    data[0..4].copy_from_slice(&last_lba_32.to_be_bytes());
                    data[4..8].copy_from_slice(&(BLOCK_SIZE as u32).to_be_bytes());
                    send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                }
                0x9E => {
                    // SERVICE ACTION IN (16) -> READ CAPACITY (16)
                    if (cdb[1] & 0x1F) == 0x10 {
                        let lun = lun_arc.lock().await;
                        let last_lba = (lun.size_bytes / BLOCK_SIZE).saturating_sub(1);
                        drop(lun);
                        let mut data = [0u8; 32];
                        data[0..8].copy_from_slice(&last_lba.to_be_bytes());
                        data[8..12].copy_from_slice(&(BLOCK_SIZE as u32).to_be_bytes());
                        send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                    } else {
                        send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x05, 0x20, 0x00))).await
                    }
                }
                0x1A => {
                    // MODE SENSE (6)
                    let lun = lun_arc.lock().await;
                    let wp = if lun.read_only { 0x80 } else { 0x00 };
                    drop(lun);
                    let data = [3u8, 0x00, wp, 0x00];
                    send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                }
                0x5A => {
                    // MODE SENSE (10)
                    let lun = lun_arc.lock().await;
                    let wp = if lun.read_only { 0x80 } else { 0x00 };
                    drop(lun);
                    let data = [0x00, 0x06, 0x00, wp, 0x00, 0x00, 0x00, 0x00];
                    send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                }
                0x28 => {
                    // READ (10)
                    let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]) as u64;
                    let blocks = u16::from_be_bytes([cdb[7], cdb[8]]) as usize;
                    let byte_len = blocks * (BLOCK_SIZE as usize);
                    let mut lun = lun_arc.lock().await;
                    let read_res = lun.read_blocks(lba, byte_len).await;
                    drop(lun);
                    match read_res {
                        Ok(data) => {
                            ctx.metrics.reads_total.fetch_add(1, Ordering::Relaxed);
                            ctx.metrics.bytes_read.fetch_add(data.len() as u64, Ordering::Relaxed);
                            send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                        }
                        Err(_) => {
                            ctx.metrics.errors.fetch_add(1, Ordering::Relaxed);
                            send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x03, 0x11, 0x00))).await
                        }
                    }
                }
                0x88 => {
                    // READ (16)
                    let lba = u64::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5], cdb[6], cdb[7], cdb[8], cdb[9]]);
                    let blocks = u32::from_be_bytes([cdb[10], cdb[11], cdb[12], cdb[13]]) as usize;
                    let byte_len = blocks * (BLOCK_SIZE as usize);
                    let mut lun = lun_arc.lock().await;
                    let read_res = lun.read_blocks(lba, byte_len).await;
                    drop(lun);
                    match read_res {
                        Ok(data) => {
                            ctx.metrics.reads_total.fetch_add(1, Ordering::Relaxed);
                            ctx.metrics.bytes_read.fetch_add(data.len() as u64, Ordering::Relaxed);
                            send_scsi_data_in(&mut stream, &mut session, &itt, &data, expected_len).await
                        }
                        Err(_) => {
                            ctx.metrics.errors.fetch_add(1, Ordering::Relaxed);
                            send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x03, 0x11, 0x00))).await
                        }
                    }
                }
                0x2A | 0x8A => {
                    // WRITE (10) / WRITE (16)
                    let (lba, byte_len) = if scsi_op == 0x2A {
                        let l = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]) as u64;
                        let b = u16::from_be_bytes([cdb[7], cdb[8]]) as usize;
                        (l, b * (BLOCK_SIZE as usize))
                    } else {
                        let l = u64::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5], cdb[6], cdb[7], cdb[8], cdb[9]]);
                        let b = u32::from_be_bytes([cdb[10], cdb[11], cdb[12], cdb[13]]) as usize;
                        (l, b * (BLOCK_SIZE as usize))
                    };
                    let data = match receive_write_data(&mut stream, &mut session, &itt, &pdu.data, byte_len).await {
                        Ok(d) => d,
                        Err(_) => {
                            ctx.metrics.errors.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    };
                    let mut lun = lun_arc.lock().await;
                    if lun.read_only {
                        drop(lun);
                        send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x07, 0x27, 0x00))).await
                    } else {
                        let wres = lun.write_blocks(lba, &data);
                        drop(lun);
                        match wres {
                            Ok(()) => {
                                ctx.metrics.writes_total.fetch_add(1, Ordering::Relaxed);
                                ctx.metrics.bytes_written.fetch_add(data.len() as u64, Ordering::Relaxed);
                                send_scsi_status(&mut stream, &mut session, &itt, SCSI_GOOD, None).await
                            }
                            Err(_) => {
                                ctx.metrics.errors.fetch_add(1, Ordering::Relaxed);
                                send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x05, 0x21, 0x00))).await
                            }
                        }
                    }
                }
                _ => {
                    send_scsi_status(&mut stream, &mut session, &itt, SCSI_CHECK_CONDITION, Some((0x05, 0x20, 0x00))).await
                }
            };

            if res.is_err() {
                break;
            }
        }
    }

    // Dropping LUN 1 VolatileWritebackVolume automatically wipes RAM cache + deletes SSD scratch!
    session.luns.clear();
    if session.holds_super_lock {
        ctx.super_lock.release();
    }

    ctx.metrics.active_sessions.fetch_sub(1, Ordering::Relaxed);
}

pub async fn run_iscsi_server(
    config: Arc<ServerConfig>,
    server_ip: Ipv4Addr,
    metrics: Arc<IscsiMetrics>,
    wb_metrics: Arc<WritebackMetrics>,
    mut shutdown_rx: watch::Receiver<bool>,
    echo_stdout: bool,
) -> Result<(), String> {
    let dev_mode = std::env::var("ARWAN_DEV_MODE")
        .map(|v| v.trim() == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let (master_image_path, master_source, resolve_warnings) =
        resolve_master_image(&config, Path::new(IMAGES_FILE), dev_mode).map_err(|err| {
            logger::error(&err, echo_stdout);
            err
        })?;
    for w in &resolve_warnings {
        logger::warn(w, echo_stdout);
    }
    let master_size_bytes = fs::metadata(&master_image_path).map(|m| m.len()).unwrap_or(0);
    logger::info(
        &format!(
            "[INFO] iSCSI LUN 0 serving: {} (size={}, source={})",
            master_image_path.display(),
            master_size_bytes,
            master_source
        ),
        echo_stdout,
    );

    let default_iqn = format!("{}:target-main", config.iscsi_iqn_base);
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.iscsi_port);

    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("Gagal bind iSCSI TCP {}: {}", bind_addr, e))?;

    logger::info(
        &format!(
            "iSCSI Target aktif di TCP {} (IQN={}, LUN0={}, wb_size={}MB, wb_ram={}MB, master_cache={}MB)",
            bind_addr,
            default_iqn,
            master_image_path.display(),
            config.writeback_size_mb,
            config.writeback_ram_cache_mb,
            config.master_ram_cache_mb
        ),
        echo_stdout,
    );

    let wb_dir = PathBuf::from(&config.writeback_dir);
    let master_cache_budget = (config.master_ram_cache_mb.max(1) * 1024 * 1024) as usize;
    let master_cache = Arc::new(Mutex::new(MasterReadCache::new(
        master_cache_budget,
        Arc::clone(&wb_metrics),
    )));
    let ctx = Arc::new(IscsiTargetContext {
        config,
        server_ip,
        master_image_path,
        writeback_dir: wb_dir,
        default_iqn,
        metrics,
        wb_metrics,
        master_cache,
        super_lock: Arc::new(SuperModeLock::default()),
        next_tsih: AtomicU32::new(1),
        echo_stdout,
    });

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    logger::info("iSCSI Target menerima sinyal shutdown.", echo_stdout);
                    break;
                }
            }
            res = listener.accept() => {
                match res {
                    Ok((stream, peer)) => {
                        let c = Arc::clone(&ctx);
                        tokio::spawn(async move {
                            handle_session(stream, c, peer).await;
                        });
                    }
                    Err(e) => {
                        logger::warn(&format!("iSCSI accept error: {}", e), echo_stdout);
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

    #[tokio::test]
    async fn iscsi_login_report_luns_rw_and_readonly_protect() {
        let tmp = std::env::temp_dir().join(format!("arwan-iscsi-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let cfg = ServerConfig {
            images_dir: tmp.join("images").to_str().unwrap().to_string(),
            writeback_dir: tmp.join("wb").to_str().unwrap().to_string(),
            shared_folder_dir: tmp.join("shared").to_str().unwrap().to_string(),
            writeback_size_mb: 16,
            ..Default::default()
        };
        let (master, _, _) =
            resolve_master_image(&cfg, &tmp.join("empty-images.json"), true).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let wb_metrics = Arc::new(WritebackMetrics::default());
        let master_cache = Arc::new(Mutex::new(MasterReadCache::new(
            1024 * 1024,
            Arc::clone(&wb_metrics),
        )));
        let ctx = Arc::new(IscsiTargetContext {
            config: Arc::new(cfg),
            server_ip: Ipv4Addr::LOCALHOST,
            master_image_path: master,
            writeback_dir: tmp.join("wb"),
            default_iqn: "iqn.2026-12.local.arwan:target-main".to_string(),
            metrics: Arc::new(IscsiMetrics::default()),
            wb_metrics,
            master_cache,
            super_lock: Arc::new(SuperModeLock::default()),
            next_tsih: AtomicU32::new(1),
            echo_stdout: false,
        });
        let srv_ctx = Arc::clone(&ctx);
        let srv = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            handle_session(stream, srv_ctx, peer).await;
        });

        let mut client = TcpStream::connect(addr).await.unwrap();

        // 1. Login directly to FullFeaturePhase (CSG=1, NSG=3, Transit=1)
        let kv = encode_kv_params(&[
            ("InitiatorName", "iqn.2026-12.test:client".to_string()),
            ("TargetName", "iqn.2026-12.local.arwan:target-main".to_string()),
            ("SessionType", "Normal".to_string()),
            ("HeaderDigest", "None".to_string()),
            ("DataDigest", "None".to_string()),
            ("MaxRecvDataSegmentLength", "65536".to_string()),
        ]);
        let mut bhs = [0u8; BHS_LEN];
        bhs[0] = OP_LOGIN_REQ | 0x40;
        bhs[1] = 0x80 | (1 << 2) | 3; // T=1, CSG=1, NSG=3
        bhs[8..14].copy_from_slice(&[0x00, 0x02, 0x3D, 0x00, 0x00, 0x01]);
        bhs[16..20].copy_from_slice(&1u32.to_be_bytes());
        write_pdu(&mut client, &mut bhs, &kv).await.unwrap();
        let login_resp = read_pdu(&mut client).await.unwrap();
        assert_eq!(login_resp.opcode, OP_LOGIN_RESP);
        assert_eq!(login_resp.bhs[36], 0); // Status success

        // 2. REPORT LUNS -> expect LUN 0 and LUN 1
        let mut cdb = [0u8; BHS_LEN];
        cdb[0] = OP_SCSI_CMD;
        cdb[1] = 0x40 | 0x80; // Read + Final
        cdb[16..20].copy_from_slice(&2u32.to_be_bytes());
        cdb[20..24].copy_from_slice(&64u32.to_be_bytes());
        cdb[32] = 0xA0;
        write_pdu(&mut client, &mut cdb, &[]).await.unwrap();
        let r_luns = read_pdu(&mut client).await.unwrap();
        assert_eq!(r_luns.opcode, OP_DATA_IN);
        assert_eq!(u32::from_be_bytes([r_luns.data[0], r_luns.data[1], r_luns.data[2], r_luns.data[3]]), 16);

        // 3. WRITE (10) 512 bytes to LUN 1 -> GOOD
        let payload = vec![0xA5u8; 512];
        let mut w1 = [0u8; BHS_LEN];
        w1[0] = OP_SCSI_CMD;
        w1[1] = 0x20 | 0x80; // Write + Final
        w1[9] = 1; // LUN 1
        w1[16..20].copy_from_slice(&3u32.to_be_bytes());
        w1[20..24].copy_from_slice(&512u32.to_be_bytes());
        w1[32] = 0x2A; // WRITE(10)
        w1[39] = 0; w1[40] = 1; // 1 block
        write_pdu(&mut client, &mut w1, &payload).await.unwrap();
        let w1_resp = read_pdu(&mut client).await.unwrap();
        assert_eq!(w1_resp.opcode, OP_SCSI_RESP);
        assert_eq!(w1_resp.bhs[3], SCSI_GOOD);

        // 4. READ (10) 512 bytes back from LUN 1 -> matches 0xA5
        let mut rd1 = [0u8; BHS_LEN];
        rd1[0] = OP_SCSI_CMD;
        rd1[1] = 0x40 | 0x80;
        rd1[9] = 1; // LUN 1
        rd1[16..20].copy_from_slice(&4u32.to_be_bytes());
        rd1[20..24].copy_from_slice(&512u32.to_be_bytes());
        rd1[32] = 0x28; // READ(10)
        rd1[39] = 0; rd1[40] = 1;
        write_pdu(&mut client, &mut rd1, &[]).await.unwrap();
        let rd1_resp = read_pdu(&mut client).await.unwrap();
        assert_eq!(rd1_resp.opcode, OP_DATA_IN);
        assert_eq!(rd1_resp.data, payload);

        // 5. WRITE (10) to LUN 0 -> CHECK CONDITION (read-only master protected!)
        let mut w0 = [0u8; BHS_LEN];
        w0[0] = OP_SCSI_CMD;
        w0[1] = 0x20 | 0x80;
        w0[9] = 0; // LUN 0
        w0[16..20].copy_from_slice(&5u32.to_be_bytes());
        w0[20..24].copy_from_slice(&512u32.to_be_bytes());
        w0[32] = 0x2A;
        w0[39] = 0; w0[40] = 1;
        write_pdu(&mut client, &mut w0, &payload).await.unwrap();
        let w0_resp = read_pdu(&mut client).await.unwrap();
        assert_eq!(w0_resp.opcode, OP_SCSI_RESP);
        assert_eq!(w0_resp.bhs[3], SCSI_CHECK_CONDITION);

        // 6. Logout
        let mut lo = [0u8; BHS_LEN];
        lo[0] = OP_LOGOUT_REQ | 0x40;
        lo[1] = 0x80;
        lo[16..20].copy_from_slice(&6u32.to_be_bytes());
        write_pdu(&mut client, &mut lo, &[]).await.unwrap();
        let lo_resp = read_pdu(&mut client).await.unwrap();
        assert_eq!(lo_resp.opcode, OP_LOGOUT_RESP);

        let _ = srv.await;
        let _ = fs::remove_dir_all(&tmp);
    }

    fn write_images_fixture(path: &Path, items: Vec<ImageInfo>) {
        fs::write(path, serde_json::to_string(&items).unwrap()).unwrap();
    }

    #[test]
    fn resolve_master_image_handles_all_cases() {
        let tmp = std::env::temp_dir().join(format!("arwan-iscsi-resolve-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let cfg = ServerConfig {
            images_dir: tmp.join("images").to_str().unwrap().to_string(),
            writeback_dir: tmp.join("wb").to_str().unwrap().to_string(),
            shared_folder_dir: tmp.join("shared").to_str().unwrap().to_string(),
            ..Default::default()
        };
        fs::create_dir_all(&cfg.images_dir).unwrap();
        let images_json = tmp.join("images.json");

        // (a) Active .raw set -> used with source="images.json" (warns if < 1 GB)
        let active_raw = tmp.join("images").join("win11.raw");
        fs::write(&active_raw, vec![0u8; 4096]).unwrap();
        write_images_fixture(
            &images_json,
            vec![ImageInfo {
                id: "win11".to_string(),
                name: "Win11".to_string(),
                file_path: active_raw.display().to_string(),
                size_bytes: 4096,
                active: true,
                published_at: "2026-12-27".to_string(),
                os_family: "Windows 11".to_string(),
                restore_points: Vec::new(),
            }],
        );
        let (p, src, warns) = resolve_master_image(&cfg, &images_json, false).unwrap();
        assert_eq!(p, active_raw);
        assert_eq!(src, "images.json");
        assert!(warns.iter().any(|w| w.contains("< 1 GB")));

        // (b) No active + dev mode -> fallback + WARN
        write_images_fixture(&images_json, vec![]);
        let (p_fb, src_fb, warns_fb) = resolve_master_image(&cfg, &images_json, true).unwrap();
        assert!(p_fb.ends_with("arwan-master-test.raw"));
        assert_eq!(src_fb, "fallback");
        assert!(warns_fb.iter().any(|w| w.contains("[WARN]")));

        // (c) No active + prod mode -> refuse [CRITICAL]
        let err_c = resolve_master_image(&cfg, &images_json, false).unwrap_err();
        assert!(err_c.contains("[CRITICAL]"));

        // (d) .wim active -> refuse
        let active_wim = tmp.join("images").join("win11.wim");
        fs::write(&active_wim, vec![0u8; 1024]).unwrap();
        write_images_fixture(
            &images_json,
            vec![ImageInfo {
                id: "wim".to_string(),
                name: "Win11 WIM".to_string(),
                file_path: active_wim.display().to_string(),
                size_bytes: 1024,
                active: true,
                published_at: "2026-12-27".to_string(),
                os_family: "Windows 11".to_string(),
                restore_points: Vec::new(),
            }],
        );
        let err_d = resolve_master_image(&cfg, &images_json, false).unwrap_err();
        assert!(err_d.contains("flat .raw"));

        // (e) Missing file -> refuse
        write_images_fixture(
            &images_json,
            vec![ImageInfo {
                id: "missing".to_string(),
                name: "Missing".to_string(),
                file_path: tmp.join("images").join("nope.raw").display().to_string(),
                size_bytes: 1024,
                active: true,
                published_at: "2026-12-27".to_string(),
                os_family: "Windows 11".to_string(),
                restore_points: Vec::new(),
            }],
        );
        let err_e = resolve_master_image(&cfg, &images_json, false).unwrap_err();
        assert!(err_e.contains("not found"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
