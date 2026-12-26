//! Local Named Pipe IPC server with token authentication.

use crate::clients::{self, RegistryStore};
use crate::config;
use crate::controller::ComponentController;
use crate::dhcp::DhcpMetrics;
use crate::drivers;
use crate::health;
use crate::http::HttpMetrics;
use crate::iscsi::IscsiMetrics;
use crate::logger;
use crate::tftp::TftpMetrics;
use crate::writeback::{SuperModeLock, WritebackMetrics};
use arwan_shared::{
    decode_json_line,
    disks_config::{
        load_disks_config, save_disks_config, validate_disk_config, DiskRole, DiskVolumeEntry,
        DisksConfigFile, DISKS_CONFIG_REL_PATH,
    },
    encode_json_line, validate_storage_layout, ComponentKind, ConfigSnapshot, IpcCommand,
    IpcPayload, IpcRequest, IpcResponse, ServerConfig, ServiceStatus, DATA_DIR, IPC_PIPE_NAME,
    TOKEN_FILE,
};
use chrono::Local;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::{watch, RwLock};

pub struct SharedState {
    pub status: Arc<RwLock<ServiceStatus>>,
    pub controller: Arc<ComponentController>,
    pub registry: Arc<RwLock<RegistryStore>>,
    pub start_instant: Instant,
    pub auth_token: String,
    pub echo_stdout: bool,
    pub dhcp_metrics: Arc<DhcpMetrics>,
    pub tftp_metrics: Arc<TftpMetrics>,
    pub http_metrics: Arc<HttpMetrics>,
    pub iscsi_metrics: Arc<IscsiMetrics>,
    pub wb_metrics: Arc<WritebackMetrics>,
    pub super_lock: Arc<SuperModeLock>,
    pub dhcp_mode_label: String,
    pub bind_ip_label: String,
    pub tftp_root_label: String,
    pub http_url_label: String,
    pub iscsi_iqn_label: String,
    pub agent_token: String,
    pub server_config: Arc<ServerConfig>,
}

/// Loads existing IPC token or creates a new 256-bit random hex token.
pub fn init_auth_token() -> Result<String, String> {
    logger::ensure_data_dir()?;
    let path = Path::new(TOKEN_FILE);
    if path.exists() {
        let existing = fs::read_to_string(path)
            .map_err(|e| format!("Gagal membaca {}: {}", TOKEN_FILE, e))?;
        let trimmed = existing.trim().to_string();
        if trimmed.len() >= 32 {
            return Ok(trimmed);
        }
    }

    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| format!("Gagal membuat token acak: {}", e))?;
    let hex: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    fs::write(path, format!("{}\n", hex))
        .map_err(|e| format!("Gagal menulis token ke {}: {}", TOKEN_FILE, e))?;
    Ok(hex)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn create_pipe_server(first_instance: bool) -> std::io::Result<NamedPipeServer> {
    ServerOptions::new()
        .first_pipe_instance(first_instance)
        .reject_remote_clients(true)
        .max_instances(32)
        .create(IPC_PIPE_NAME)
}

pub async fn run_ipc_server(
    state: Arc<SharedState>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let mut server = create_pipe_server(true)
        .map_err(|e| format!("Gagal membuat named pipe {}: {}", IPC_PIPE_NAME, e))?;

    logger::info(
        &format!("IPC named pipe aktif di {}", IPC_PIPE_NAME),
        state.echo_stdout,
    );

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    logger::info("IPC server menerima sinyal shutdown.", state.echo_stdout);
                    break;
                }
            }
            res = server.connect() => {
                match res {
                    Ok(()) => {
                        let connected_pipe = server;
                        let next_server = match create_pipe_server(false) {
                            Ok(s) => s,
                            Err(e) => {
                                logger::error(
                                    &format!("Gagal membuat instance pipe berikutnya: {}", e),
                                    state.echo_stdout,
                                );
                                break;
                            }
                        };
                        server = next_server;

                        let st = Arc::clone(&state);
                        tokio::spawn(async move {
                            handle_client(connected_pipe, st).await;
                        });
                    }
                    Err(e) => {
                        logger::warn(
                            &format!("Error saat accept named pipe: {}", e),
                            state.echo_stdout,
                        );
                    }
                }
            }
        }
    }

    Ok(())
}

async fn handle_client(pipe: NamedPipeServer, state: Arc<SharedState>) {
    let (reader, mut writer) = tokio::io::split(pipe);
    let mut lines = BufReader::new(reader).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }

        let response = match decode_json_line::<IpcRequest>(&line) {
            Ok(req) => {
                if !constant_time_eq(req.token.trim(), &state.auth_token) {
                    logger::warn("Permintaan IPC ditolak: token tidak valid.", state.echo_stdout);
                    IpcResponse::err("Autentikasi IPC gagal: token tidak valid")
                } else {
                    dispatch_command(req.command, &state).await
                }
            }
            Err(e) => IpcResponse::err(format!("Format permintaan IPC tidak valid: {}", e)),
        };

        let encoded = match encode_json_line(&response) {
            Ok(s) => s,
            Err(e) => format!("{{\"ok\":false,\"error\":\"{}\",\"payload\":null}}\n", e),
        };

        if writer.write_all(encoded.as_bytes()).await.is_err() {
            break;
        }
        if writer.flush().await.is_err() {
            break;
        }
    }
}

async fn dispatch_command(cmd: IpcCommand, state: &SharedState) -> IpcResponse {
    match cmd {
        IpcCommand::Ping => IpcResponse::ok(IpcPayload::Pong {
            timestamp: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        }),
        IpcCommand::GetStatus => {
            let mut snapshot = state.status.read().await.clone();
            snapshot.uptime_secs = state.start_instant.elapsed().as_secs();
            let reg = state.registry.read().await;
            snapshot.clients_total = reg.clients.len();
            snapshot.clients_online = reg.clients.iter().filter(|c| c.online).count();
            drop(reg);

            for c in &mut snapshot.components {
                match c.kind {
                    ComponentKind::Dhcp if c.running => {
                        let req = state.dhcp_metrics.requests_seen.load(Ordering::Relaxed);
                        let off = state.dhcp_metrics.offers_sent.load(Ordering::Relaxed);
                        let ack = state.dhcp_metrics.acks_sent.load(Ordering::Relaxed);
                        let leases = state.dhcp_metrics.active_leases.load(Ordering::Relaxed);
                        c.detail = format!(
                            "mode={} | next-server={} | req={} offer={} ack={} lease={}",
                            state.dhcp_mode_label, state.bind_ip_label, req, off, ack, leases
                        );
                    }
                    ComponentKind::Tftp if c.running => {
                        let ok = state.tftp_metrics.completed_transfers.load(Ordering::Relaxed);
                        let act = state.tftp_metrics.active_transfers.load(Ordering::Relaxed);
                        let fail = state.tftp_metrics.failed_transfers.load(Ordering::Relaxed);
                        let bytes = state.tftp_metrics.bytes_sent.load(Ordering::Relaxed);
                        c.detail = format!(
                            "root={} | ok={} aktif={} gagal={} sent={} KB",
                            state.tftp_root_label, ok, act, fail, bytes / 1024
                        );
                    }
                    ComponentKind::Http if c.running => {
                        let req = state.http_metrics.requests_total.load(Ordering::Relaxed);
                        let rng = state.http_metrics.range_requests.load(Ordering::Relaxed);
                        let nf = state.http_metrics.not_found.load(Ordering::Relaxed);
                        let bytes = state.http_metrics.bytes_sent.load(Ordering::Relaxed);
                        c.detail = format!(
                            "url={} | req={} range={} 404={} sent={} KB",
                            state.http_url_label, req, rng, nf, bytes / 1024
                        );
                    }
                    ComponentKind::Iscsi if c.running => {
                        let sess = state.iscsi_metrics.active_sessions.load(Ordering::Relaxed);
                        let logins = state.iscsi_metrics.total_logins.load(Ordering::Relaxed);
                        let rd = state.iscsi_metrics.reads_total.load(Ordering::Relaxed);
                        let wr = state.iscsi_metrics.writes_total.load(Ordering::Relaxed);
                        c.detail = format!(
                            "IQN={} | sess={} logins={} read={} write={}",
                            state.iscsi_iqn_label, sess, logins, rd, wr
                        );
                    }
                    _ => {}
                }
            }

            IpcResponse::ok(IpcPayload::Status(snapshot))
        }
        IpcCommand::GetLogs { max_lines } => {
            let lines = logger::read_last_lines(max_lines);
            IpcResponse::ok(IpcPayload::Logs(lines))
        }
        IpcCommand::ControlComponent { kind, action } => {
            match state.controller.control(kind, action).await {
                Ok(msg) => IpcResponse::ok(IpcPayload::Message(msg)),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::GetConfig => {
            let current = config::load_or_create_config(None)
                .unwrap_or_else(|_| (*state.server_config).clone());
            let available_drives = tokio::task::spawn_blocking(|| {
                let mut list = Vec::new();
                if let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() {
                    for d in &disks {
                        let m = d.mount_point().to_string_lossy().to_string();
                        if let Some(p) = arwan_shared::extract_drive_prefix(&m) {
                            let free_gb = d.available_space() as f64 / (1024.0 * 1024.0 * 1024.0);
                            let total_gb = d.total_space() as f64 / (1024.0 * 1024.0 * 1024.0);
                            list.push(format!("{p} ({free_gb:.0}/{total_gb:.0} GB free)"));
                        }
                    }
                }
                list
            })
            .await
            .unwrap_or_default();
            IpcResponse::ok(IpcPayload::Config(ConfigSnapshot {
                config: current,
                server_ip: state.bind_ip_label.clone(),
                agent_token: state.agent_token.clone(),
                available_drives,
            }))
        }
        IpcCommand::SaveConfig(new_cfg) => match config::save_config(&new_cfg) {
            Ok(()) => {
                logger::info("Konfigurasi server disimpan melalui Console UI.", state.echo_stdout);
                IpcResponse::ok(IpcPayload::Message(
                    "Pengaturan tersimpan! Restart service (ArwanDisklessService) agar perubahan port/storage/DHCP aktif.".to_string(),
                ))
            }
            Err(e) => IpcResponse::err(e),
        },
        IpcCommand::GetDisksConfig => {
            let path = resolve_disks_config_path();
            let cfg = tokio::task::spawn_blocking({
                let p = path.clone();
                move || load_and_refresh_disks_config(&p)
            })
            .await
            .unwrap_or_default();
            IpcResponse::ok(IpcPayload::DisksConfig {
                path: path.display().to_string(),
                config: cfg,
            })
        }
        IpcCommand::SaveDisksConfig(mut new_cfg) => {
            let check = validate_disk_config(&new_cfg);
            if !check.valid {
                return IpcResponse::err(format!(
                    "Disk configuration validation failed: {}",
                    check.errors.join(" | ")
                ));
            }
            let path = resolve_disks_config_path();
            new_cfg.last_updated = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
            new_cfg.schema_version = 1;
            match save_disks_config(&path, &new_cfg) {
                Ok(()) => {
                    logger::info(
                        &format!(
                            "Disk role assignments persisted to {} (dry_run_only={}, no physical disk commands executed).",
                            path.display(),
                            new_cfg.dry_run_only
                        ),
                        state.echo_stdout,
                    );
                    IpcResponse::ok(IpcPayload::Message(format!(
                        "Saved disk role state to {}. No diskpart, format, chkdsk, or data movement commands were executed.",
                        path.display()
                    )))
                }
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::GetServerHealth => {
            let cfg = Arc::clone(&state.server_config);
            let snap = tokio::task::spawn_blocking(move || health::collect_server_health(&cfg))
                .await
                .unwrap_or_else(|_| health::collect_server_health(&state.server_config));
            IpcResponse::ok(IpcPayload::ServerHealth(snap))
        }
        IpcCommand::GetStorageWarnings => {
            IpcResponse::ok(IpcPayload::Warnings(validate_storage_layout(&state.server_config)))
        }
        IpcCommand::GetWritebackStats => {
            IpcResponse::ok(IpcPayload::WritebackStats(state.wb_metrics.snapshot()))
        }
        IpcCommand::ListDrivers => {
            let dir = state.server_config.driver_repo_dir.clone();
            let list = tokio::task::spawn_blocking(move || drivers::scan_driver_repository(&dir))
                .await
                .unwrap_or_default();
            IpcResponse::ok(IpcPayload::Drivers(list))
        }
        IpcCommand::DetectHardwareIds => {
            let dir = state.server_config.driver_repo_dir.clone();
            let devs = tokio::task::spawn_blocking(move || {
                let repo = drivers::scan_driver_repository(&dir);
                drivers::detect_local_nic_gpu_devices(&repo)
            })
            .await
            .unwrap_or_default();
            IpcResponse::ok(IpcPayload::HardwareDevices(devs))
        }
        IpcCommand::ListClients => {
            let reg = state.registry.read().await;
            IpcResponse::ok(IpcPayload::Clients(reg.clients.clone()))
        }
        IpcCommand::AddClient(rec) => {
            let mut reg = state.registry.write().await;
            match reg.add_client(rec) {
                Ok(c) => IpcResponse::ok(IpcPayload::Message(format!("Client '{}' ditambahkan", c.id))),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::BulkAddClients(req) => {
            let mut reg = state.registry.write().await;
            match reg.bulk_add(req) {
                Ok(n) => IpcResponse::ok(IpcPayload::Message(format!("{} client berhasil ditambahkan", n))),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::UpdateClient(rec) => {
            let mut reg = state.registry.write().await;
            match reg.update_client(rec) {
                Ok(()) => IpcResponse::ok(IpcPayload::Message("Client diperbarui".to_string())),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::DeleteClients { ids } => {
            let mut reg = state.registry.write().await;
            match reg.delete_clients(&ids) {
                Ok(n) => IpcResponse::ok(IpcPayload::Message(format!("{} client dihapus", n))),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::BatchAssignImage {
            ids,
            image_id,
            restore_point_id,
        } => {
            let mut reg = state.registry.write().await;
            match reg.batch_assign_image(&ids, &image_id, &restore_point_id) {
                Ok(n) => IpcResponse::ok(IpcPayload::Message(format!(
                    "{} client diarahkan ke image={} restore_point={}",
                    n, image_id, restore_point_id
                ))),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::SetSuperMode {
            client_id,
            enable,
            restore_point_label,
        } => {
            let mut reg = state.registry.write().await;
            if enable {
                // Enforce exclusive single-writer lock across all clients!
                if let Some(other) = reg
                    .clients
                    .iter()
                    .find(|c| c.super_mode && c.id != client_id)
                {
                    return IpcResponse::err(format!(
                        "Super Mode sedang dikunci oleh client '{}' ({}). Nonaktifkan dulu sebelum membuka client lain.",
                        other.hostname, other.id
                    ));
                }
                let _ = state.super_lock.try_acquire();
                let Some(c) = reg.clients.iter_mut().find(|c| c.id == client_id) else {
                    state.super_lock.release();
                    return IpcResponse::err(format!("Client '{}' tidak ditemukan", client_id));
                };
                c.super_mode = true;
                let host = c.hostname.clone();
                let _ = reg.save_clients();
                logger::info(&format!("Super Mode DIAKTIFKAN untuk {} ({})", host, client_id), state.echo_stdout);
                IpcResponse::ok(IpcPayload::Message(format!(
                    "Super Mode AKTIF (eksklusif) untuk {host}. Update Windows/game/driver, lalu klik Selesai & Simpan RP."
                )))
            } else {
                let (host, img_id) = match reg.clients.iter_mut().find(|c| c.id == client_id) {
                    Some(c) => {
                        c.super_mode = false;
                        (c.hostname.clone(), c.image_id.clone())
                    }
                    None => return IpcResponse::err(format!("Client '{}' tidak ditemukan", client_id)),
                };
                let _ = reg.save_clients();
                state.super_lock.release();

                let mut msg = format!("Super Mode DINONAKTIFKAN untuk {host} (lock dilepas).");
                if let Some(lbl) = restore_point_label {
                    if !lbl.trim().is_empty() {
                        match reg.add_restore_point(
                            &img_id,
                            lbl.trim(),
                            &format!("Dicatat setelah Super Mode pada {host} (metadata RP; snapshot blok penuh butuh VHDX differencing/CoW)"),
                        ) {
                            Ok(rp_id) => {
                                msg.push_str(&format!(" Restore point baru: {rp_id} ('{}').", lbl.trim()));
                            }
                            Err(e) => {
                                msg.push_str(&format!(" (Gagal simpan RP: {e})"));
                            }
                        }
                    }
                }
                logger::info(&msg, state.echo_stdout);
                IpcResponse::ok(IpcPayload::Message(msg))
            }
        }
        IpcCommand::ExportClientsCsv => {
            let reg = state.registry.read().await;
            IpcResponse::ok(IpcPayload::Csv(reg.export_csv()))
        }
        IpcCommand::ListImages => {
            let reg = state.registry.read().await;
            IpcResponse::ok(IpcPayload::Images(reg.images.clone()))
        }
        IpcCommand::SetActiveImage { image_id } => {
            let mut reg = state.registry.write().await;
            match reg.set_active_image(&image_id) {
                Ok(updated) => {
                    logger::info(
                        &format!(
                            "Active master image updated to '{}' (persisted to images.json). Restart iSCSI/service to serve the new LUN 0.",
                            image_id
                        ),
                        state.echo_stdout,
                    );
                    IpcResponse::ok(IpcPayload::Images(updated))
                }
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcCommand::WakeClient { mac } => match clients::send_wake_on_lan(&mac) {
            Ok(()) => {
                logger::info(&format!("Wake-on-LAN magic packet dikirim ke {}", mac), state.echo_stdout);
                IpcResponse::ok(IpcPayload::Message(format!("Magic packet WoL dikirim ke {}", mac)))
            }
            Err(e) => IpcResponse::err(e),
        },
        IpcCommand::ReportGameEvent(ev) => {
            let mut reg = state.registry.write().await;
            reg.push_game_event(ev);
            IpcResponse::ok(IpcPayload::Message("Event game tercatat".to_string()))
        }
        IpcCommand::ListGameEvents { max_items } => {
            let reg = state.registry.read().await;
            let cap = max_items.clamp(1, 500);
            let start = reg.game_events.len().saturating_sub(cap);
            IpcResponse::ok(IpcPayload::GameEvents(reg.game_events[start..].to_vec()))
        }
    }
}

fn resolve_disks_config_path() -> PathBuf {
    if let Ok(env_path) = std::env::var("ARWAN_DISKS_CONFIG") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join(DISKS_CONFIG_REL_PATH);
            if beside.exists() {
                return beside;
            }
            if let Some(parent) = dir.parent() {
                let up = parent.join(DISKS_CONFIG_REL_PATH);
                if up.exists() {
                    return up;
                }
            }
        }
    }
    Path::new(DATA_DIR).join(DISKS_CONFIG_REL_PATH)
}

/// Read-only helper returning Windows `Get-Volume` HealthStatus/Label per drive letter (e.g. `"E:" -> ("Warning", "WD Purple")`).
/// Never runs chkdsk, diskpart, format, or any modifying command.
fn query_readonly_volume_info() -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    let script = "Get-Volume | Where-Object { $_.DriveLetter } | Select-Object DriveLetter,FileSystemLabel,HealthStatus | ConvertTo-Json -Compress";
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output();
    let Ok(out) = output else {
        return map;
    };
    if !out.status.success() {
        return map;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return map;
    }
    let parsed: Result<serde_json::Value, _> = serde_json::from_str(trimmed);
    let Ok(val) = parsed else {
        return map;
    };
    let items: Vec<&serde_json::Value> = match &val {
        serde_json::Value::Array(arr) => arr.iter().collect(),
        obj @ serde_json::Value::Object(_) => vec![obj],
        _ => Vec::new(),
    };
    for item in items {
        let letter = item
            .get("DriveLetter")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_uppercase();
        if letter.is_empty() {
            continue;
        }
        let key = format!("{}:", letter.trim_end_matches(':'));
        let health = item
            .get("HealthStatus")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown")
            .to_string();
        let label = item
            .get("FileSystemLabel")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        map.insert(key, (health, label));
    }
    map
}

fn load_and_refresh_disks_config(path: &Path) -> DisksConfigFile {
    let mut existing = load_disks_config(path).unwrap_or_default();
    let mut by_drive: HashMap<String, DiskVolumeEntry> = existing
        .disks
        .drain(..)
        .map(|d| (d.drive_letter.to_ascii_uppercase(), d))
        .collect();

    let vol_info = query_readonly_volume_info();
    let mut refreshed = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() {
        for d in &disks {
            let mount = d.mount_point().to_string_lossy().to_string();
            let Some(drv) = arwan_shared::extract_drive_prefix(&mount) else {
                continue;
            };
            if !seen.insert(drv.clone()) {
                continue;
            }
            let size_gb = (d.total_space() as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0;
            let free_gb = (d.available_space() as f64 / (1024.0 * 1024.0 * 1024.0) * 10.0).round() / 10.0;
            let fs_name = d.file_system().to_string_lossy().to_string();
            let (health_status, vol_label) = vol_info
                .get(&drv)
                .cloned()
                .unwrap_or_else(|| ("Unknown".to_string(), String::new()));

            let prev = by_drive.remove(&drv);
            let label = if !vol_label.is_empty() {
                vol_label
            } else {
                prev.as_ref().map(|p| p.label.clone()).unwrap_or_default()
            };
            let role = prev.as_ref().map(|p| p.role).unwrap_or(DiskRole::Unused);
            let lun = prev.as_ref().and_then(|p| p.lun);
            let notes = prev.as_ref().map(|p| p.notes.clone()).unwrap_or_default();

            refreshed.push(DiskVolumeEntry {
                drive_letter: drv,
                label,
                file_system: if fs_name.is_empty() { "Unknown".to_string() } else { fs_name },
                size_gb,
                free_gb,
                health_status,
                role,
                lun,
                notes,
            });
        }
    }

    // Preserve any saved entries that were not currently enumerated (e.g. offline/mock entries).
    for (_drv, leftover) in by_drive {
        refreshed.push(leftover);
    }

    refreshed.sort_by(|a, b| a.drive_letter.cmp(&b.drive_letter));
    existing.disks = refreshed;
    existing.schema_version = 1;
    existing
}
