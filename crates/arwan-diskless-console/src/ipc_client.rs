//! Named pipe IPC client helpers for `arwan-diskless-console`.

use arwan_shared::{
    decode_json_line, disks_config::DisksConfigFile, encode_json_line, load_ipc_token,
    BulkAddRequest, ClientRecord, ComponentAction, ComponentKind, ConfigSnapshot,
    DetectedHardwareDevice, DriverInfInfo, GameTelemetryEvent, ImageInfo, IpcCommand, IpcPayload,
    IpcRequest, IpcResponse, ServerConfig, ServerHealthSnapshot, ServiceStatus,
    WritebackStatsSnapshot, IPC_PIPE_NAME,
};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::thread;
use std::time::Duration;

fn open_pipe() -> Result<std::fs::File, String> {
    let mut last_err = String::new();
    for _ in 0..5 {
        match OpenOptions::new().read(true).write(true).open(IPC_PIPE_NAME) {
            Ok(f) => return Ok(f),
            Err(e) if e.raw_os_error() == Some(231) => {
                last_err = e.to_string();
                thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                return Err(format!(
                    "Tidak dapat terhubung ke pipe {}: {}",
                    IPC_PIPE_NAME, e
                ));
            }
        }
    }
    Err(format!("Named pipe {} sibuk: {}", IPC_PIPE_NAME, last_err))
}

pub fn send_command(command: IpcCommand) -> Result<IpcResponse, String> {
    let token = load_ipc_token()?;
    let req = IpcRequest { token, command };
    let payload = encode_json_line(&req)?;

    let mut pipe = open_pipe()?;
    pipe.write_all(payload.as_bytes())
        .map_err(|e| format!("Gagal mengirim perintah IPC: {}", e))?;
    pipe.flush()
        .map_err(|e| format!("Gagal flush pipe IPC: {}", e))?;

    let mut reader = BufReader::new(pipe);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("Gagal membaca respons IPC: {}", e))?;

    if line.trim().is_empty() {
        return Err("Respons IPC kosong dari service".to_string());
    }

    let resp: IpcResponse = decode_json_line(&line)?;
    if !resp.ok {
        return Err(resp
            .error
            .unwrap_or_else(|| "Permintaan IPC ditolak oleh service".to_string()));
    }
    Ok(resp)
}

pub struct DashboardSnapshot {
    pub status: ServiceStatus,
    pub logs: Vec<String>,
    pub wb: Option<WritebackStatsSnapshot>,
    pub warnings: Vec<String>,
}

pub fn fetch_dashboard() -> Result<DashboardSnapshot, String> {
    let status = match send_command(IpcCommand::GetStatus)?.payload {
        Some(IpcPayload::Status(s)) => s,
        _ => return Err("Payload status tidak valid".to_string()),
    };
    let logs = match send_command(IpcCommand::GetLogs { max_lines: 150 })?.payload {
        Some(IpcPayload::Logs(l)) => l,
        _ => Vec::new(),
    };
    let wb = match send_command(IpcCommand::GetWritebackStats)?.payload {
        Some(IpcPayload::WritebackStats(w)) => Some(w),
        _ => None,
    };
    let warnings = match send_command(IpcCommand::GetStorageWarnings)?.payload {
        Some(IpcPayload::Warnings(w)) => w,
        _ => Vec::new(),
    };
    Ok(DashboardSnapshot {
        status,
        logs,
        wb,
        warnings,
    })
}

pub fn control_component(kind: ComponentKind, action: ComponentAction) -> Result<String, String> {
    match send_command(IpcCommand::ControlComponent { kind, action })?.payload {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("OK".to_string()),
    }
}

pub fn fetch_config() -> Result<ConfigSnapshot, String> {
    match send_command(IpcCommand::GetConfig)?.payload {
        Some(IpcPayload::Config(c)) => Ok(c),
        _ => Err("Payload config tidak valid".to_string()),
    }
}

pub fn save_config(cfg: ServerConfig) -> Result<String, String> {
    match send_command(IpcCommand::SaveConfig(cfg))?.payload {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("Pengaturan tersimpan".to_string()),
    }
}

pub fn fetch_disks_config() -> Result<(String, DisksConfigFile), String> {
    match send_command(IpcCommand::GetDisksConfig)?.payload {
        Some(IpcPayload::DisksConfig { path, config }) => Ok((path, config)),
        _ => Err("Invalid disks config payload".to_string()),
    }
}

pub fn save_disks_config(cfg: DisksConfigFile) -> Result<String, String> {
    match send_command(IpcCommand::SaveDisksConfig(cfg))?.payload {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("Disk role state saved to config/disks.json".to_string()),
    }
}

pub fn fetch_clients() -> Result<Vec<ClientRecord>, String> {
    match send_command(IpcCommand::ListClients)?.payload {
        Some(IpcPayload::Clients(c)) => Ok(c),
        _ => Ok(Vec::new()),
    }
}

pub fn bulk_add_clients(req: BulkAddRequest) -> Result<String, String> {
    match send_command(IpcCommand::BulkAddClients(req))?.payload {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("OK".to_string()),
    }
}

pub fn delete_clients(ids: Vec<String>) -> Result<String, String> {
    match send_command(IpcCommand::DeleteClients { ids })?.payload {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("OK".to_string()),
    }
}

pub fn batch_assign_image(
    ids: Vec<String>,
    image_id: String,
    restore_point_id: String,
) -> Result<String, String> {
    match send_command(IpcCommand::BatchAssignImage {
        ids,
        image_id,
        restore_point_id,
    })?
    .payload
    {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("OK".to_string()),
    }
}

pub fn set_super_mode(
    client_id: String,
    enable: bool,
    restore_point_label: Option<String>,
) -> Result<String, String> {
    match send_command(IpcCommand::SetSuperMode {
        client_id,
        enable,
        restore_point_label,
    })?
    .payload
    {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("OK".to_string()),
    }
}

pub fn export_clients_csv() -> Result<String, String> {
    match send_command(IpcCommand::ExportClientsCsv)?.payload {
        Some(IpcPayload::Csv(csv)) => Ok(csv),
        _ => Err("Payload CSV tidak valid".to_string()),
    }
}

pub fn wake_client(mac: String) -> Result<String, String> {
    match send_command(IpcCommand::WakeClient { mac })?.payload {
        Some(IpcPayload::Message(m)) => Ok(m),
        _ => Ok("OK".to_string()),
    }
}

pub fn fetch_images() -> Result<Vec<ImageInfo>, String> {
    match send_command(IpcCommand::ListImages)?.payload {
        Some(IpcPayload::Images(imgs)) => Ok(imgs),
        _ => Ok(Vec::new()),
    }
}

pub fn set_active_image(image_id: String) -> Result<Vec<ImageInfo>, String> {
    match send_command(IpcCommand::SetActiveImage { image_id })?.payload {
        Some(IpcPayload::Images(imgs)) => Ok(imgs),
        _ => Err("Invalid SetActiveImage payload".to_string()),
    }
}

pub fn fetch_drivers() -> Result<(Vec<DriverInfInfo>, Vec<DetectedHardwareDevice>), String> {
    let infs = match send_command(IpcCommand::ListDrivers)?.payload {
        Some(IpcPayload::Drivers(d)) => d,
        _ => Vec::new(),
    };
    let devs = match send_command(IpcCommand::DetectHardwareIds)?.payload {
        Some(IpcPayload::HardwareDevices(h)) => h,
        _ => Vec::new(),
    };
    Ok((infs, devs))
}

pub fn fetch_server_health() -> Result<ServerHealthSnapshot, String> {
    match send_command(IpcCommand::GetServerHealth)?.payload {
        Some(IpcPayload::ServerHealth(h)) => Ok(h),
        _ => Err("Payload kesehatan server tidak valid".to_string()),
    }
}

pub fn fetch_game_events() -> Result<Vec<GameTelemetryEvent>, String> {
    match send_command(IpcCommand::ListGameEvents { max_items: 200 })?.payload {
        Some(IpcPayload::GameEvents(e)) => Ok(e),
        _ => Ok(Vec::new()),
    }
}
