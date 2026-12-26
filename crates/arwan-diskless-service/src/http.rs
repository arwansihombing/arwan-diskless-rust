//! Pure-Rust HTTP/iPXE Boot + LAN Image Upload + Client Agent API Server (`axum`).

use crate::clients::RegistryStore;
use crate::logger;
use crate::tftp::resolve_safe_path;
use arwan_shared::{
    BrandingConfig, ClientHeartbeatRequest, ClientPolicyResponse, ClientRecord,
    ClientRegisterRequest, ClientStatusResponse, GameTelemetryEvent, ServerConfig,
    UploadChunkResponse, UploadCompleteResponse, UploadInitRequest, UploadInitResponse,
    AGENT_TOKEN_FILE, BRANDING_DIR,
};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Local;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpListener;
use tokio::sync::{watch, Mutex, RwLock};
use tokio_util::io::ReaderStream;

const STREAM_CHUNK_BYTES: usize = 65_536;
const TEST_HTTP_PAYLOAD_BYTES: usize = 1_048_576;
const MAX_UPLOAD_CHUNK_BYTES: usize = 32 * 1024 * 1024; // 32 MiB per PUT chunk

#[derive(Default)]
pub struct HttpMetrics {
    pub requests_total: AtomicU64,
    pub range_requests: AtomicU64,
    pub not_found: AtomicU64,
    pub errors: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub bytes_uploaded: AtomicU64,
}

#[derive(Clone)]
pub struct UploadSession {
    image_id: String,
    name: String,
    file_ext: String,
    part_path: PathBuf,
    final_path: PathBuf,
    total_bytes: u64,
    received_bytes: u64,
}

#[derive(Clone)]
pub struct HttpAppState {
    pub config: Arc<ServerConfig>,
    pub server_ip: Ipv4Addr,
    pub root: PathBuf,
    pub metrics: Arc<HttpMetrics>,
    pub registry: Arc<RwLock<RegistryStore>>,
    pub agent_token: String,
    pub uploads: Arc<Mutex<HashMap<String, UploadSession>>>,
    pub echo_stdout: bool,
}

/// Loads existing LAN agent/upload token or creates a random 32-char hex token.
pub fn init_agent_token() -> Result<String, String> {
    logger::ensure_data_dir()?;
    let path = Path::new(AGENT_TOKEN_FILE);
    if path.exists() {
        let s = fs::read_to_string(path)
            .map_err(|e| format!("Gagal membaca {}: {}", AGENT_TOKEN_FILE, e))?;
        let trimmed = s.trim().to_string();
        if trimmed.len() >= 16 {
            return Ok(trimmed);
        }
    }
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).map_err(|e| format!("Gagal generate agent token: {}", e))?;
    let hex: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    fs::write(path, format!("{}\n", hex))
        .map_err(|e| format!("Gagal menulis {}: {}", AGENT_TOKEN_FILE, e))?;
    Ok(hex)
}

fn check_agent_auth(headers: &HeaderMap, expected: &str) -> Result<(), Response> {
    let provided = headers
        .get("x-arwan-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .unwrap_or("");
    if provided.is_empty() || provided != expected {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Token X-Arwan-Token tidak valid atau kosong".to_string(),
        )
            .into_response());
    }
    Ok(())
}

fn sanitize_id(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    if s.is_empty() {
        "uploaded-image".to_string()
    } else {
        s
    }
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    ok: bool,
    service: &'static str,
    server_ip: String,
    http_port: u16,
    iscsi_port: u16,
    target_iqn_base: String,
    http_root: String,
    boot_wim_present: bool,
    bootmgfw_efi_present: bool,
}

#[derive(Debug, Deserialize)]
pub struct IpxeQuery {
    pub mac: Option<String>,
    #[allow(dead_code)]
    pub ip: Option<String>,
    pub mode: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct MacQuery {
    pub mac: String,
}

#[derive(Debug, Deserialize)]
pub struct OffsetQuery {
    pub offset: u64,
    pub raw_len: Option<u64>,
}

pub fn ensure_http_root(root: &str) -> Result<(), String> {
    let base = Path::new(root);
    for sub in ["", "efi", "wim", "ipxe"] {
        let p = if sub.is_empty() {
            base.to_path_buf()
        } else {
            base.join(sub)
        };
        if !p.exists() {
            fs::create_dir_all(&p)
                .map_err(|e| format!("Gagal membuat direktori HTTP {}: {}", p.display(), e))?;
        }
    }

    let readme = base.join("README.txt");
    if !readme.exists() {
        let text = concat!(
            "Arwan Diskless HTTP Boot Root\r\n",
            "=============================\r\n",
            "- efi\\bootmgfw.efi   : Windows 11 Microsoft-signed UEFI bootloader (Secure Boot)\r\n",
            "- wim\\boot.wim       : WinPE boot image\r\n",
            "- wim\\boot.sdi       : Windows System Deployment Image\r\n",
            "- wim\\BCD            : Boot Configuration Data\r\n",
            "- wim\\wimboot        : iPXE wimboot loader\r\n"
        );
        let _ = fs::write(readme, text);
    }

    let test_bin = base.join("arwan-http-test.bin");
    if !test_bin.exists() {
        let mut buf = Vec::with_capacity(TEST_HTTP_PAYLOAD_BYTES);
        for i in 0..TEST_HTTP_PAYLOAD_BYTES {
            buf.push((i % 251) as u8);
        }
        let _ = fs::write(test_bin, buf);
    }

    Ok(())
}

pub fn render_ipxe_script(
    server_ip: Ipv4Addr,
    config: &ServerConfig,
    mac: Option<&str>,
    mode: Option<&str>,
) -> String {
    let base_url = format!("http://{}:{}", server_ip, config.http_port);
    let mac_slug = mac
        .unwrap_or("default")
        .replace([':', '-'], "")
        .to_ascii_lowercase();
    let target_iqn = format!("{}:client-{}", config.iscsi_iqn_base, mac_slug);
    let iscsi_uri = format!(
        "iscsi:{}:tcp:{}:0:{}",
        server_ip, config.iscsi_port, target_iqn
    );

    if matches!(mode, Some("sanboot")) {
        format!(
            "#!ipxe\n\
             # Arwan Diskless - Direct iSCSI SAN boot script\n\
             echo Arwan Diskless: sanboot {iscsi_uri}\n\
             set keep-san 1\n\
             sanboot --no-describe {iscsi_uri} || goto failed\n\
             :failed\n\
             echo Gagal sanboot iSCSI.\n\
             shell\n"
        )
    } else {
        format!(
            "#!ipxe\n\
             # Arwan Diskless - HTTP wimboot + iSCSI target reference\n\
             echo Arwan Diskless HTTP Boot ({base_url})\n\
             set http-base {base_url}\n\
             set iscsi-target {iscsi_uri}\n\
             kernel ${{http-base}}/wim/wimboot\n\
             initrd ${{http-base}}/wim/BCD        BCD\n\
             initrd ${{http-base}}/wim/boot.sdi   boot.sdi\n\
             initrd ${{http-base}}/wim/boot.wim   boot.wim\n\
             boot || goto failed\n\
             :failed\n\
             echo WinPE wimboot gagal. Pastikan boot.wim, BCD, boot.sdi, wimboot tersedia.\n\
             echo Target iSCSI: ${{iscsi-target}}\n\
             shell\n"
        )
    }
}

fn guess_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("ipxe") | Some("txt") | Some("cmd") | Some("ini") => "text/plain; charset=utf-8",
        Some("json") => "application/json",
        Some("xml") => "application/xml",
        Some("efi") => "application/efi",
        _ => "application/octet-stream",
    }
}

pub fn parse_range_header(raw: &str, total_len: u64) -> Result<(u64, u64), ()> {
    let trimmed = raw.trim();
    let spec = trimmed.strip_prefix("bytes=").ok_or(())?;
    if spec.contains(',') || total_len == 0 {
        return Err(());
    }
    let (start_s, end_s) = spec.split_once('-').ok_or(())?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().map_err(|_| ())?;
        if suffix == 0 {
            return Err(());
        }
        Ok((total_len.saturating_sub(suffix), total_len - 1))
    } else {
        let start: u64 = start_s.parse().map_err(|_| ())?;
        if start >= total_len {
            return Err(());
        }
        let end = if end_s.is_empty() {
            total_len - 1
        } else {
            let parsed: u64 = end_s.parse().map_err(|_| ())?;
            parsed.min(total_len - 1)
        };
        if start > end {
            return Err(());
        }
        Ok((start, end))
    }
}

async fn handle_health(State(state): State<HttpAppState>) -> Json<HealthResponse> {
    state.metrics.requests_total.fetch_add(1, Ordering::Relaxed);
    let boot_wim_present = state.root.join("wim").join("boot.wim").is_file();
    let bootmgfw_efi_present = state.root.join("efi").join("bootmgfw.efi").is_file();
    Json(HealthResponse {
        ok: true,
        service: "arwan-diskless-http",
        server_ip: state.server_ip.to_string(),
        http_port: state.config.http_port,
        iscsi_port: state.config.iscsi_port,
        target_iqn_base: state.config.iscsi_iqn_base.clone(),
        http_root: state.root.display().to_string(),
        boot_wim_present,
        bootmgfw_efi_present,
    })
}

async fn handle_ipxe_script(
    State(state): State<HttpAppState>,
    Query(q): Query<IpxeQuery>,
) -> Response {
    state.metrics.requests_total.fetch_add(1, Ordering::Relaxed);
    let body = render_ipxe_script(
        state.server_ip,
        &state.config,
        q.mac.as_deref(),
        q.mode.as_deref(),
    );
    state
        .metrics
        .bytes_sent
        .fetch_add(body.len() as u64, Ordering::Relaxed);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Streaming Image Upload Endpoints (Client PC SSD -> Server Master Image SSD)
// ---------------------------------------------------------------------------

async fn handle_upload_init(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    Json(req): Json<UploadInitRequest>,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    let safe_id = sanitize_id(&req.image_id);
    let ext = match req.file_ext.to_ascii_lowercase().as_str() {
        "vhdx" => "vhdx",
        "wim" => "wim",
        "esd" => "esd",
        _ => "raw",
    };

    let images_dir = PathBuf::from(&state.config.images_dir);
    if let Err(e) = fs::create_dir_all(&images_dir) {
        return (StatusCode::INTERNAL_SERVER_ERROR, format!("Gagal membuat folder images: {}", e)).into_response();
    }

    let part_path = images_dir.join(format!("{}.{}.upload.part", safe_id, ext));
    let final_path = images_dir.join(format!("{}.{}", safe_id, ext));
    let existing_offset = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let upload_id = format!("{}-{}", safe_id, ext);

    let session = UploadSession {
        image_id: safe_id,
        name: req.name,
        file_ext: ext.to_string(),
        part_path: part_path.clone(),
        final_path,
        total_bytes: req.total_bytes,
        received_bytes: existing_offset,
    };

    state.uploads.lock().await.insert(upload_id.clone(), session);
    logger::info(
        &format!(
            "Upload init: id={} ({} bytes, resume_offset={})",
            upload_id, req.total_bytes, existing_offset
        ),
        state.echo_stdout,
    );

    Json(UploadInitResponse {
        upload_id,
        offset: existing_offset,
        target_path: part_path.display().to_string(),
    })
    .into_response()
}

async fn handle_upload_chunk(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    AxumPath(upload_id): AxumPath<String>,
    Query(q): Query<OffsetQuery>,
    body: Bytes,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    let mut map = state.uploads.lock().await;
    let Some(session) = map.get_mut(&upload_id) else {
        return (StatusCode::NOT_FOUND, "Upload session tidak ditemukan").into_response();
    };

    let part_path = session.part_path.clone();
    let offset = q.offset;
    let expected_raw_len = q.raw_len;
    let wire_len = body.len() as u64;
    let is_gzip = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.eq_ignore_ascii_case("gzip"))
        .unwrap_or(false);

    let write_res = tokio::task::spawn_blocking(move || -> Result<u64, String> {
        let decompressed: Vec<u8>;
        let to_write: &[u8] = if is_gzip {
            let mut dec = GzDecoder::new(&body[..]);
            let mut out = Vec::new();
            dec.read_to_end(&mut out)
                .map_err(|e| format!("Dekompresi gzip gagal: {}", e))?;
            decompressed = out;
            &decompressed
        } else {
            &body[..]
        };

        let written_len = to_write.len() as u64;
        if let Some(exp) = expected_raw_len {
            if written_len != exp {
                return Err(format!(
                    "Integrity check gagal: panjang hasil ({written_len}) != raw_len ({exp})"
                ));
            }
        }

        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| format!("Gagal buka part file: {}", e))?;
        f.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Gagal seek offset {offset}: {}", e))?;
        f.write_all(to_write)
            .map_err(|e| format!("Gagal tulis chunk: {}", e))?;
        Ok(written_len)
    })
    .await;

    match write_res {
        Ok(Ok(written_len)) => {
            session.received_bytes = session.received_bytes.max(offset + written_len);
            state.metrics.bytes_uploaded.fetch_add(wire_len, Ordering::Relaxed);
            Json(UploadChunkResponse {
                ok: true,
                received_offset: offset + written_len,
            })
            .into_response()
        }
        Ok(Err(msg)) => (StatusCode::BAD_REQUEST, msg).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Worker tulis chunk gagal").into_response(),
    }
}

async fn handle_upload_complete(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    AxumPath(upload_id): AxumPath<String>,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    let session = match state.uploads.lock().await.remove(&upload_id) {
        Some(s) => s,
        None => return (StatusCode::NOT_FOUND, "Upload session tidak ditemukan").into_response(),
    };

    if session.total_bytes > 0 && session.received_bytes < session.total_bytes {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "Upload belum lengkap ({} / {} bytes)",
                session.received_bytes, session.total_bytes
            ),
        )
            .into_response();
    }

    let _ = fs::remove_file(&session.final_path);
    if let Err(e) = fs::rename(&session.part_path, &session.final_path) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Gagal finalisasi file image: {}", e),
        )
            .into_response();
    }

    let final_size = fs::metadata(&session.final_path).map(|m| m.len()).unwrap_or(0);
    let final_str = session.final_path.display().to_string();
    let mut reg = state.registry.write().await;
    let _ = reg.register_uploaded_image(&session.image_id, &session.name, &final_str, final_size);
    drop(reg);

    logger::info(
        &format!(
            "Upload SELESAI: id={} ext={} ({} bytes) -> {}",
            session.image_id, session.file_ext, final_size, final_str
        ),
        state.echo_stdout,
    );

    Json(UploadCompleteResponse {
        ok: true,
        image_id: session.image_id,
        final_path: final_str,
        size_bytes: final_size,
    })
    .into_response()
}

// ---------------------------------------------------------------------------
// Client Agent API (First-boot Station Picker, Heartbeat, Playnite Telemetry)
// ---------------------------------------------------------------------------

async fn handle_client_status(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    Query(q): Query<MacQuery>,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    let mac_norm = q.mac.trim().to_ascii_uppercase();
    let reg = state.registry.read().await;
    let found = reg
        .clients
        .iter()
        .find(|c| c.mac.eq_ignore_ascii_case(&mac_norm))
        .cloned();
    drop(reg);

    Json(ClientStatusResponse {
        registered: found.is_some(),
        client: found,
        shared_folder_path: format!(r"\\{}\ArwanShared", state.server_ip),
    })
    .into_response()
}

async fn handle_client_register(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    Json(req): Json<ClientRegisterRequest>,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    let mac_norm = req.mac.trim().to_ascii_uppercase();
    let mut reg = state.registry.write().await;
    let id = format!("pc-{:02}", req.station_number);

    let record = ClientRecord {
        id: id.clone(),
        station_number: req.station_number,
        hostname: req.hostname.clone(),
        mac: mac_norm.clone(),
        ip: req.ip.clone(),
        group_name: if req.group_name.trim().is_empty() {
            "Regular".to_string()
        } else {
            req.group_name.clone()
        },
        online: true,
        boot_status: "Online (Agent)".to_string(),
        last_seen: Some(Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
        ..Default::default()
    };

    let res = if reg.clients.iter().any(|c| c.id == id || c.mac.eq_ignore_ascii_case(&mac_norm)) {
        if let Some(pos) = reg
            .clients
            .iter()
            .position(|c| c.mac.eq_ignore_ascii_case(&mac_norm) || c.id == id)
        {
            reg.clients[pos].station_number = record.station_number;
            reg.clients[pos].hostname = record.hostname;
            reg.clients[pos].mac = record.mac;
            reg.clients[pos].ip = record.ip;
            reg.clients[pos].group_name = record.group_name;
            reg.clients[pos].online = true;
            reg.clients[pos].boot_status = record.boot_status;
            reg.clients[pos].last_seen = record.last_seen;
            reg.save_clients()
        } else {
            Ok(())
        }
    } else {
        reg.add_client(record).map(|_| ())
    };
    drop(reg);

    match res {
        Ok(()) => {
            logger::info(
                &format!(
                    "Client Agent registrasi: PC-{} ({}) MAC={} IP={}",
                    req.station_number, req.hostname, mac_norm, req.ip
                ),
                state.echo_stdout,
            );
            Json(serde_json::json!({ "ok": true, "client_id": id })).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn handle_client_heartbeat(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    Json(req): Json<ClientHeartbeatRequest>,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    let mac_norm = req.mac.trim().to_ascii_uppercase();
    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let mut reg = state.registry.write().await;

    let live_branding: BrandingConfig = crate::config::load_or_create_config(None)
        .map(|c| c.branding)
        .unwrap_or_else(|_| state.config.branding.clone());

    let policy = if let Some(c) = reg
        .clients
        .iter_mut()
        .find(|c| c.mac.eq_ignore_ascii_case(&mac_norm))
    {
        c.online = true;
        c.boot_status = "Online (Agent)".to_string();
        c.ip = req.ip;
        c.last_seen = Some(now);
        if req.rustdesk_id.is_some() {
            c.rustdesk_id = req.rustdesk_id;
        }
        c.hardware_info = Some(req.hardware_info);
        let pol = ClientPolicyResponse {
            registered: true,
            client_id: Some(c.id.clone()),
            station_number: Some(c.station_number),
            hostname: Some(c.hostname.clone()),
            audio_volume: c.audio_volume,
            display_resolution: c.display_resolution.clone(),
            disable_task_manager: c.disable_task_manager,
            billing_lock_enabled: c.billing_lock_enabled,
            shared_folder_enabled: c.shared_folder_enabled,
            shared_folder_path: format!(r"\\{}\ArwanShared", state.server_ip),
            branding: live_branding,
        };
        let _ = reg.save_clients();
        pol
    } else {
        ClientPolicyResponse {
            registered: false,
            client_id: None,
            station_number: None,
            hostname: None,
            audio_volume: 75,
            display_resolution: "1920x1080@144".to_string(),
            disable_task_manager: false,
            billing_lock_enabled: false,
            shared_folder_enabled: true,
            shared_folder_path: format!(r"\\{}\ArwanShared", state.server_ip),
            branding: live_branding,
        }
    };
    drop(reg);

    Json(policy).into_response()
}

async fn handle_client_game_event(
    State(state): State<HttpAppState>,
    headers: HeaderMap,
    Json(ev): Json<GameTelemetryEvent>,
) -> Response {
    if let Err(resp) = check_agent_auth(&headers, &state.agent_token) {
        return resp;
    }

    logger::info(
        &format!(
            "Playnite event: client={} game='{}' kind={} exit={:?}",
            ev.client_id, ev.game_name, ev.event_kind, ev.exit_code
        ),
        state.echo_stdout,
    );
    let mut reg = state.registry.write().await;
    reg.push_game_event(ev);
    drop(reg);

    Json(serde_json::json!({ "ok": true })).into_response()
}

// ---------------------------------------------------------------------------
// File Streaming Endpoints
// ---------------------------------------------------------------------------

async fn handle_files_get(State(s): State<HttpAppState>, AxumPath(f): AxumPath<String>, h: HeaderMap) -> Response {
    serve_file_streaming_direct(s, "", f, h, false).await
}
async fn handle_files_head(State(s): State<HttpAppState>, AxumPath(f): AxumPath<String>, h: HeaderMap) -> Response {
    serve_file_streaming_direct(s, "", f, h, true).await
}
async fn handle_wim_get(State(s): State<HttpAppState>, AxumPath(f): AxumPath<String>, h: HeaderMap) -> Response {
    serve_file_streaming_direct(s, "wim", f, h, false).await
}
async fn handle_wim_head(State(s): State<HttpAppState>, AxumPath(f): AxumPath<String>, h: HeaderMap) -> Response {
    serve_file_streaming_direct(s, "wim", f, h, true).await
}
async fn handle_efi_get(State(s): State<HttpAppState>, AxumPath(f): AxumPath<String>, h: HeaderMap) -> Response {
    serve_file_streaming_direct(s, "efi", f, h, false).await
}
async fn handle_efi_head(State(s): State<HttpAppState>, AxumPath(f): AxumPath<String>, h: HeaderMap) -> Response {
    serve_file_streaming_direct(s, "efi", f, h, true).await
}

async fn serve_file_streaming_direct(
    state: HttpAppState,
    sub_dir: &str,
    filename: String,
    headers: HeaderMap,
    is_head: bool,
) -> Response {
    state.metrics.requests_total.fetch_add(1, Ordering::Relaxed);
    let base = if sub_dir.is_empty() {
        state.root.clone()
    } else {
        state.root.join(sub_dir)
    };

    let safe_path = match resolve_safe_path(&base, &filename) {
        Ok(p) => p,
        Err(msg) => {
            state.metrics.not_found.fetch_add(1, Ordering::Relaxed);
            let status = if msg == "File tidak ditemukan" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::FORBIDDEN
            };
            return (status, msg.to_string()).into_response();
        }
    };

    let mut file = match File::open(&safe_path).await {
        Ok(f) => f,
        Err(e) => {
            state.metrics.errors.fetch_add(1, Ordering::Relaxed);
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("Gagal membuka file: {}", e)).into_response();
        }
    };

    let total_len = match file.metadata().await {
        Ok(m) => m.len(),
        Err(e) => {
            state.metrics.errors.fetch_add(1, Ordering::Relaxed);
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("Gagal metadata file: {}", e)).into_response();
        }
    };

    let content_type = guess_content_type(&safe_path);
    let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());

    let (status, start, end) = if let Some(raw_range) = range_hdr {
        state.metrics.range_requests.fetch_add(1, Ordering::Relaxed);
        match parse_range_header(raw_range, total_len) {
            Ok((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
            Err(()) => {
                let mut resp = (StatusCode::RANGE_NOT_SATISFIABLE, "Range not satisfiable").into_response();
                if let Ok(v) = HeaderValue::from_str(&format!("bytes */{}", total_len)) {
                    resp.headers_mut().insert(header::CONTENT_RANGE, v);
                }
                return resp;
            }
        }
    } else if total_len == 0 {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::OK;
        resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        resp.headers_mut().insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        resp.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        return resp;
    } else {
        (StatusCode::OK, 0, total_len - 1)
    };

    let send_len = (end - start) + 1;
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp_headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(v) = HeaderValue::from_str(&send_len.to_string()) {
        resp_headers.insert(header::CONTENT_LENGTH, v);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end, total_len)) {
            resp_headers.insert(header::CONTENT_RANGE, v);
        }
    }

    if is_head {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = status;
        *resp.headers_mut() = resp_headers;
        return resp;
    }

    if start > 0 {
        if let Err(e) = file.seek(SeekFrom::Start(start)).await {
            return (StatusCode::INTERNAL_SERVER_ERROR, format!("Gagal seek file: {}", e)).into_response();
        }
    }

    state.metrics.bytes_sent.fetch_add(send_len, Ordering::Relaxed);
    let limited = file.take(send_len);
    let stream = ReaderStream::with_capacity(limited, STREAM_CHUNK_BYTES);
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = status;
    *resp.headers_mut() = resp_headers;
    resp
}

async fn handle_branding_get(
    AxumPath(filename): AxumPath<String>,
) -> Response {
    let base = PathBuf::from(BRANDING_DIR);
    let safe_path = match resolve_safe_path(&base, &filename) {
        Ok(p) => p,
        Err(msg) => return (StatusCode::NOT_FOUND, msg.to_string()).into_response(),
    };
    match tokio::fs::read(&safe_path).await {
        Ok(bytes) => {
            let ct = match safe_path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("png") => "image/png",
                Some("jpg") | Some("jpeg") => "image/jpeg",
                Some("bmp") => "image/bmp",
                _ => "application/octet-stream",
            };
            (StatusCode::OK, [(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, "File branding tidak ditemukan").into_response(),
    }
}

pub fn build_router(state: HttpAppState) -> Router {
    let _ = fs::create_dir_all(BRANDING_DIR);
    Router::new()
        .route("/health", get(handle_health))
        .route("/boot.ipxe", get(handle_ipxe_script))
        .route("/ipxe/script", get(handle_ipxe_script))
        .route("/files/{filename}", get(handle_files_get).head(handle_files_head))
        .route("/wim/{filename}", get(handle_wim_get).head(handle_wim_head))
        .route("/efi/{filename}", get(handle_efi_get).head(handle_efi_head))
        .route("/api/branding/{filename}", get(handle_branding_get))
        // Upload API (Client PC SSD -> Server Master Image SSD)
        .route("/api/upload/init", post(handle_upload_init))
        .route(
            "/api/upload/chunk/{upload_id}",
            put(handle_upload_chunk).layer(DefaultBodyLimit::max(MAX_UPLOAD_CHUNK_BYTES)),
        )
        .route("/api/upload/complete/{upload_id}", post(handle_upload_complete))
        // Client Agent API
        .route("/api/client/status", get(handle_client_status))
        .route("/api/client/register", post(handle_client_register))
        .route("/api/client/heartbeat", post(handle_client_heartbeat))
        .route("/api/client/game-event", post(handle_client_game_event))
        .with_state(state)
}

#[allow(clippy::too_many_arguments)]
pub async fn run_http_server(
    config: Arc<ServerConfig>,
    server_ip: Ipv4Addr,
    metrics: Arc<HttpMetrics>,
    registry: Arc<RwLock<RegistryStore>>,
    agent_token: String,
    mut shutdown_rx: watch::Receiver<bool>,
    echo_stdout: bool,
) -> Result<(), String> {
    ensure_http_root(&config.http_root)?;
    let root = PathBuf::from(&config.http_root);
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.http_port);

    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| format!("Gagal bind HTTP server TCP {}: {}", bind_addr, e))?;

    let state = HttpAppState {
        config: Arc::clone(&config),
        server_ip,
        root,
        metrics,
        registry,
        agent_token,
        uploads: Arc::new(Mutex::new(HashMap::new())),
        echo_stdout,
    };
    let app = build_router(state);

    logger::info(
        &format!(
            "HTTP Boot + Upload/Agent API aktif di TCP {} (url=http://{}:{})",
            bind_addr, server_ip, config.http_port
        ),
        echo_stdout,
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            loop {
                if shutdown_rx.changed().await.is_err() || *shutdown_rx.borrow() {
                    logger::info("HTTP Boot server menerima sinyal shutdown.", echo_stdout);
                    break;
                }
            }
        })
        .await
        .map_err(|e| format!("HTTP server error: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn raw_http_get(addr: SocketAddr, req: &str) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).await.unwrap();
        let header_end = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&resp[..header_end]);
        let status: u16 = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, resp[header_end + 4..].to_vec())
    }

    #[test]
    fn range_header_parser() {
        assert_eq!(parse_range_header("bytes=0-99", 1000), Ok((0, 99)));
        assert_eq!(parse_range_header("bytes=500-", 1000), Ok((500, 999)));
        assert_eq!(parse_range_header("bytes=-100", 1000), Ok((900, 999)));
        assert_eq!(parse_range_header("bytes=1000-1200", 1000), Err(()));
        assert_eq!(parse_range_header("bytes=500-200", 1000), Err(()));
    }

    #[tokio::test]
    async fn http_boot_endpoints_range_and_60_concurrent() {
        let tmp = std::env::temp_dir().join(format!("arwan-http-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        ensure_http_root(tmp.to_str().unwrap()).unwrap();
        let expected: Vec<u8> = (0..65_536usize).map(|i| (i % 251) as u8).collect();
        fs::write(tmp.join("wim").join("test.wim"), &expected).unwrap();

        let cfg = Arc::new(ServerConfig {
            http_root: tmp.to_str().unwrap().to_string(),
            http_port: 8080,
            ..Default::default()
        });
        let state = HttpAppState {
            config: cfg,
            server_ip: Ipv4Addr::new(192, 168, 8, 17),
            root: tmp.clone(),
            metrics: Arc::new(HttpMetrics::default()),
            registry: Arc::new(RwLock::new(RegistryStore::load_or_init())),
            agent_token: "test-token-1234567890".to_string(),
            uploads: Arc::new(Mutex::new(HashMap::new())),
            echo_stdout: false,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(state);
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (st, body) = raw_http_get(addr, "GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await;
        assert_eq!(st, 200);
        assert!(String::from_utf8_lossy(&body).contains("arwan-diskless-http"));

        let (st, body) = raw_http_get(addr, "GET /boot.ipxe?mac=AA:BB:CC:00:00:01 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await;
        assert_eq!(st, 200);
        let script = String::from_utf8_lossy(&body);
        assert!(script.contains("set http-base http://192.168.8.17:8080"));
        assert!(script.contains("/wim/boot.wim"));

        let (st, body) = raw_http_get(addr, "GET /wim/test.wim HTTP/1.1\r\nHost: localhost\r\nRange: bytes=1024-5119\r\nConnection: close\r\n\r\n").await;
        assert_eq!(st, 206);
        assert_eq!(body, expected[1024..=5119]);

        let (st, _) = raw_http_get(addr, "GET /wim/test.wim HTTP/1.1\r\nHost: localhost\r\nRange: bytes=999999-1000000\r\nConnection: close\r\n\r\n").await;
        assert_eq!(st, 416);

        let mut handles = Vec::new();
        for _ in 0..60 {
            let exp = expected.clone();
            handles.push(tokio::spawn(async move {
                let (st, body) = raw_http_get(addr, "GET /wim/test.wim HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await;
                assert_eq!(st, 200);
                assert_eq!(body, exp);
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        srv.abort();
        let _ = fs::remove_dir_all(&tmp);
    }
}
