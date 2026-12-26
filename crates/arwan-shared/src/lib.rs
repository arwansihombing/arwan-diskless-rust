//! Shared constants, metadata, config, dedicated storage layout, client registry,
//! SMART/health telemetry, agent/upload DTOs, and IPC protocol types for Arwan Diskless.

pub mod allowlist;
pub mod disks_config;
pub mod http_client;
pub mod nic_manifest;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const APP_NAME: &str = "Arwan Diskless";
pub const SERVICE_NAME: &str = "ArwanDisklessService";
pub const SERVICE_DISPLAY_NAME: &str = "Arwan Diskless Service";
pub const SERVICE_DESCRIPTION: &str =
    "Arwan Diskless native Windows service (DHCP, TFTP, HTTP, iSCSI, volatile write-back)";

pub const IPC_PIPE_NAME: &str = r"\\.\pipe\arwan-diskless";
pub const DATA_DIR: &str = r"C:\ProgramData\ArwanDiskless";
pub const LOG_FILE: &str = r"C:\ProgramData\ArwanDiskless\service.log";
pub const TOKEN_FILE: &str = r"C:\ProgramData\ArwanDiskless\ipc.token";
pub const AGENT_TOKEN_FILE: &str = r"C:\ProgramData\ArwanDiskless\agent.token";
pub const CONFIG_FILE: &str = r"C:\ProgramData\ArwanDiskless\config.json";
pub const CLIENTS_FILE: &str = r"C:\ProgramData\ArwanDiskless\clients.json";
pub const IMAGES_FILE: &str = r"C:\ProgramData\ArwanDiskless\images.json";
pub const TFTP_ROOT_DIR: &str = r"C:\ProgramData\ArwanDiskless\tftpboot";
pub const HTTP_ROOT_DIR: &str = r"C:\ProgramData\ArwanDiskless\httpboot";
pub const IMAGES_DIR: &str = r"C:\ProgramData\ArwanDiskless\images";
pub const WRITEBACK_DIR: &str = r"C:\ProgramData\ArwanDiskless\writeback";
pub const SHARED_FOLDER_DIR: &str = r"C:\ProgramData\ArwanDiskless\shared";
pub const DRIVER_REPO_DIR: &str = r"C:\ProgramData\ArwanDiskless\drivers";
pub const BRANDING_DIR: &str = r"C:\ProgramData\ArwanDiskless\branding";

pub const DEFAULT_DHCP_PORT: u16 = 67;
pub const DEFAULT_TFTP_PORT: u16 = 69;
pub const DEFAULT_HTTP_PORT: u16 = 8080;
pub const DEFAULT_ISCSI_PORT: u16 = 3260;

pub const DEFAULT_BOOT_FILE_UEFI: &str = "bootmgfw.efi";
pub const DEFAULT_BOOT_FILE_BIOS: &str = "undionly.kpxe";
pub const DEFAULT_ISCSI_IQN_BASE: &str = "iqn.2026-12.local.arwan";

/// Current build phase reported by all components.
pub const BUILD_STAGE: &str = "Tahap 10 — Unified Console UI/UX (Setup, Config & Management)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DhcpMode {
    Proxy,
    Full,
}

impl Default for DhcpMode {
    fn default() -> Self {
        Self::Proxy
    }
}

/// A dedicated Game Disk exported as a read-only iSCSI LUN (LUN 2, 3, 4, ...).
/// Add as many dedicated SSDs as the server hardware can hold.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameDiskConfig {
    pub id: String,
    pub label: String,
    /// Backing RAW image file or dedicated disk volume root (e.g., `F:\arwan-game-1.raw` or `F:\`).
    pub path: String,
    /// Target iSCSI LUN number (>= 2; LUN 0 = Master Image, LUN 1 = Write-back).
    pub lun: u16,
    pub enabled: bool,
}

/// Uniform warnet branding applied safely across all diskless clients via standard Windows APIs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BrandingConfig {
    pub enabled: bool,
    pub version: u64,
    /// Filename stored inside `C:\ProgramData\ArwanDiskless\branding\` (e.g. `wallpaper.png`).
    pub wallpaper_file: String,
    /// Optional lock screen image filename inside branding dir.
    pub lockscreen_file: String,
    /// `true` = Dark Mode, `false` = Light Mode (HKCU Personalize).
    pub dark_mode: bool,
}

impl Default for BrandingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            version: 1,
            wallpaper_file: String::new(),
            lockscreen_file: String::new(),
            dark_mode: true,
        }
    }
}

/// Persistent service configuration stored at `C:\ProgramData\ArwanDiskless\config.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind_ip: Option<String>,
    pub dhcp_enabled: bool,
    pub dhcp_mode: DhcpMode,
    pub dhcp_port: u16,
    pub dhcp_pool_start: String,
    pub dhcp_pool_end: String,
    pub dhcp_subnet_mask: String,
    pub dhcp_router: Option<String>,
    pub dhcp_dns: Vec<String>,
    pub dhcp_lease_secs: u32,
    pub tftp_enabled: bool,
    pub tftp_port: u16,
    pub tftp_root: String,
    pub http_enabled: bool,
    pub http_port: u16,
    pub http_root: String,
    pub iscsi_enabled: bool,
    pub iscsi_port: u16,
    pub iscsi_iqn_base: String,
    /// Dedicated SSD volume/folder for Master Windows 11 Image (1 disk = 1 role).
    pub images_dir: String,
    /// Dedicated SSD volume/folder for Volatile Write-back scratch (1 disk = 1 role).
    pub writeback_dir: String,
    pub writeback_size_mb: u64,
    /// Per-client L1 RAM cache budget for volatile write-back before spilling to SSD.
    pub writeback_ram_cache_mb: u64,
    /// Shared L1 RAM read cache for Master Image (LUN 0) across all 60 clients.
    pub master_ram_cache_mb: u64,
    /// Dedicated disk volume/folder for Client Shared Folder (1 disk = 1 role).
    pub shared_folder_dir: String,
    /// Local validated driver repository (`nic/` and `gpu/`). Never auto-downloaded at boot.
    pub driver_repo_dir: String,
    /// Zero, one, or MANY dedicated Game Disk SSDs (exported read-only as LUN 2, 3, ...).
    pub game_disks: Vec<GameDiskConfig>,
    pub boot_file_uefi: String,
    pub boot_file_bios: String,
    /// Optional path to `rustdesk.exe` for one-click Remote View/Control from Console.
    pub rustdesk_exe_path: Option<String>,
    /// Optional self-hosted RustDesk LAN ID/Rendezvous server (`hbbs`, e.g. `192.168.8.17`).
    pub rustdesk_relay_host: Option<String>,
    /// Optional self-hosted RustDesk public key (`id_ed25519.pub`).
    pub rustdesk_relay_key: Option<String>,
    /// Uniform desktop wallpaper, lock screen, and Dark/Light theme pushed to all clients.
    pub branding: BrandingConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_ip: None,
            dhcp_enabled: true,
            dhcp_mode: DhcpMode::Proxy,
            dhcp_port: DEFAULT_DHCP_PORT,
            dhcp_pool_start: "192.168.8.100".to_string(),
            dhcp_pool_end: "192.168.8.199".to_string(),
            dhcp_subnet_mask: "255.255.255.0".to_string(),
            dhcp_router: Some("192.168.8.1".to_string()),
            dhcp_dns: vec!["1.1.1.1".to_string(), "8.8.8.8".to_string()],
            dhcp_lease_secs: 3600,
            tftp_enabled: true,
            tftp_port: DEFAULT_TFTP_PORT,
            tftp_root: TFTP_ROOT_DIR.to_string(),
            http_enabled: true,
            http_port: DEFAULT_HTTP_PORT,
            http_root: HTTP_ROOT_DIR.to_string(),
            iscsi_enabled: true,
            iscsi_port: DEFAULT_ISCSI_PORT,
            iscsi_iqn_base: DEFAULT_ISCSI_IQN_BASE.to_string(),
            images_dir: IMAGES_DIR.to_string(),
            writeback_dir: WRITEBACK_DIR.to_string(),
            writeback_size_mb: 64,
            writeback_ram_cache_mb: 64,
            master_ram_cache_mb: 256,
            shared_folder_dir: SHARED_FOLDER_DIR.to_string(),
            driver_repo_dir: DRIVER_REPO_DIR.to_string(),
            game_disks: Vec::new(),
            boot_file_uefi: DEFAULT_BOOT_FILE_UEFI.to_string(),
            boot_file_bios: DEFAULT_BOOT_FILE_BIOS.to_string(),
            rustdesk_exe_path: None,
            rustdesk_relay_host: None,
            rustdesk_relay_key: None,
            branding: BrandingConfig::default(),
        }
    }
}

/// Extracts uppercase drive letter prefix like `"C:"` from a Windows path.
pub fn extract_drive_prefix(path: &str) -> Option<String> {
    let trimmed = path.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

/// Validates dedicated 1-disk-per-role policy and returns human-readable warnings.
pub fn validate_storage_layout(cfg: &ServerConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();

    let mut register = |role: &str, path: &str| {
        if let Some(drv) = extract_drive_prefix(path) {
            owners.entry(drv).or_default().push(role.to_string());
        }
    };

    register("Master Image SSD", &cfg.images_dir);
    register("Write-back SSD", &cfg.writeback_dir);
    register("Shared Folder Disk", &cfg.shared_folder_dir);

    for gd in &cfg.game_disks {
        if gd.enabled {
            register(&format!("Game Disk '{}' (LUN {})", gd.label, gd.lun), &gd.path);
            if gd.lun < 2 {
                warnings.push(format!(
                    "Game Disk '{}' memakai LUN {} — wajib >= 2 (LUN 0=Master, LUN 1=Write-back).",
                    gd.label, gd.lun
                ));
            }
        }
    }

    for (drv, roles) in &owners {
        if roles.len() > 1 {
            warnings.push(format!(
                "PERINGATAN: Drive {} dipakai bersama oleh: {}. Disarankan 1 SSD terpisah per fungsi (tanpa campur partisi/folder).",
                drv,
                roles.join(", ")
            ));
        }
    }

    if cfg.game_disks.iter().filter(|g| g.enabled).count() == 0 {
        warnings.push(
            "Belum ada Game Disk SSD terpisah yang dikonfigurasi di config.json (game_disks). Tambahkan sebanyak hardware mendukung (LUN 2, 3, ...).".to_string(),
        );
    }

    warnings
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComponentKind {
    Dhcp,
    Tftp,
    Http,
    Iscsi,
}

impl ComponentKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            ComponentKind::Dhcp => "DHCP Server (UDP 67)",
            ComponentKind::Tftp => "TFTP Server (UDP 69)",
            ComponentKind::Http => "HTTP Boot Server (TCP 8080)",
            ComponentKind::Iscsi => "iSCSI Target (TCP 3260)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentStatus {
    pub kind: ComponentKind,
    pub running: bool,
    pub state: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub service_name: String,
    pub version: String,
    pub stage: String,
    pub running: bool,
    pub pid: u32,
    pub uptime_secs: u64,
    pub started_at: String,
    pub clients_online: usize,
    pub clients_total: usize,
    pub log_file: String,
    pub components: Vec<ComponentStatus>,
}

impl Default for ServiceStatus {
    fn default() -> Self {
        Self {
            service_name: SERVICE_NAME.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            stage: BUILD_STAGE.to_string(),
            running: false,
            pid: 0,
            uptime_secs: 0,
            started_at: String::new(),
            clients_online: 0,
            clients_total: 0,
            log_file: LOG_FILE.to_string(),
            components: default_components(),
        }
    }
}

pub fn default_components() -> Vec<ComponentStatus> {
    vec![
        ComponentStatus {
            kind: ComponentKind::Dhcp,
            running: false,
            state: "Starting".to_string(),
            detail: "Menunggu inisialisasi".to_string(),
        },
        ComponentStatus {
            kind: ComponentKind::Tftp,
            running: false,
            state: "Starting".to_string(),
            detail: "Menunggu inisialisasi".to_string(),
        },
        ComponentStatus {
            kind: ComponentKind::Http,
            running: false,
            state: "Starting".to_string(),
            detail: "Menunggu inisialisasi".to_string(),
        },
        ComponentStatus {
            kind: ComponentKind::Iscsi,
            running: false,
            state: "Starting".to_string(),
            detail: "Menunggu inisialisasi".to_string(),
        },
    ]
}

// ---------------------------------------------------------------------------
// Client Registry, Grouping, Image / Restore Point & Hardware Profiles
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClientHardwareInfo {
    pub motherboard: String,
    pub cpu: String,
    pub ram_mb: u64,
    pub nic: String,
    pub gpu: String,
    pub disks: Vec<String>,
    pub smart_status: String,
    pub temps_summary: String,
    pub voltage_summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientRecord {
    pub id: String,
    pub station_number: u32,
    pub hostname: String,
    pub mac: String,
    pub ip: String,
    pub group_name: String,
    pub online: bool,
    pub boot_status: String,
    pub writeback_mb: u64,
    pub image_id: String,
    pub restore_point_id: String,
    pub super_mode: bool,
    pub pnp_nic_profile: String,
    pub pnp_gpu_profile: String,
    pub audio_volume: u8,
    pub display_resolution: String,
    pub disable_task_manager: bool,
    pub billing_lock_enabled: bool,
    pub shared_folder_enabled: bool,
    pub rustdesk_id: Option<String>,
    pub hardware_info: Option<ClientHardwareInfo>,
    pub last_seen: Option<String>,
}

impl Default for ClientRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            station_number: 1,
            hostname: "PC-01".to_string(),
            mac: String::new(),
            ip: String::new(),
            group_name: "Default".to_string(),
            online: false,
            boot_status: "Offline".to_string(),
            writeback_mb: 0,
            image_id: "default-master".to_string(),
            restore_point_id: "rp-base".to_string(),
            super_mode: false,
            pnp_nic_profile: "auto".to_string(),
            pnp_gpu_profile: "auto".to_string(),
            audio_volume: 75,
            display_resolution: "1920x1080@144".to_string(),
            disable_task_manager: false,
            billing_lock_enabled: false,
            shared_folder_enabled: true,
            rustdesk_id: None,
            hardware_info: None,
            last_seen: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkAddRequest {
    pub start_station: u32,
    pub count: u32,
    pub hostname_prefix: String,
    pub start_ip: String,
    pub group_name: String,
    pub image_id: String,
    pub restore_point_id: String,
    pub pnp_nic_profile: String,
    pub pnp_gpu_profile: String,
    pub mac_list: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestorePointInfo {
    pub id: String,
    pub label: String,
    pub created_at: String,
    pub note: String,
}

fn default_os_family() -> String {
    "Windows 11".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageInfo {
    pub id: String,
    pub name: String,
    pub file_path: String,
    pub size_bytes: u64,
    pub active: bool,
    pub published_at: String,
    #[serde(default = "default_os_family")]
    pub os_family: String,
    pub restore_points: Vec<RestorePointInfo>,
}

// ---------------------------------------------------------------------------
// Server Hardware Health Telemetry (Disks, SMART, Thermal Zones, Voltage)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskHealthInfo {
    pub name: String,
    pub mount_point: String,
    pub file_system: String,
    pub total_gb: f64,
    pub available_gb: f64,
    pub used_percent: f64,
    pub role: String,
    pub is_writeback_disk: bool,
    pub media_type: String,
    pub bus_type: String,
    pub health_status: String,
    pub volume_health_status: String,
    pub temperature_c: Option<i32>,
    pub wear_percent: Option<u32>,
    pub read_errors: Option<u64>,
    pub write_errors: Option<u64>,
    pub power_on_hours: Option<u64>,
    pub smart_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoltageProbeInfo {
    pub name: String,
    pub reading_mv: Option<i32>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerHealthSnapshot {
    pub collected_at: String,
    pub hostname: String,
    pub os_name: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub cpu_usage_percent: f32,
    pub ram_total_mb: u64,
    pub ram_used_mb: u64,
    pub ram_available_mb: u64,
    pub ram_used_percent: f64,
    pub process_count: usize,
    pub disks: Vec<DiskHealthInfo>,
    pub thermal_zones: Vec<String>,
    pub voltage_probes: Vec<VoltageProbeInfo>,
    pub sensors: Vec<String>,
    pub voltage_status: String,
    pub storage_warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Local Driver Repository (INF parsing & PCI HWID matching)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverInfInfo {
    pub path: String,
    pub file_name: String,
    pub category: String, // "NIC" | "GPU" | "Other"
    pub boot_critical: bool,
    pub provider: String,
    pub class_name: String,
    pub driver_ver: String,
    pub hardware_ids: Vec<String>,
    pub has_catalog_cat: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedHardwareDevice {
    pub class_name: String, // "Net" | "Display"
    pub friendly_name: String,
    pub status: String,
    pub pci_hw_id: String,
    pub matched_inf: Option<String>,
}

// ---------------------------------------------------------------------------
// Playnite Game Launch & Crash Telemetry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameTelemetryEvent {
    pub timestamp: String,
    pub client_id: String,
    pub game_name: String,
    pub event_kind: String, // "launch" | "exit" | "crash"
    pub exit_code: Option<i32>,
    pub detail: String,
}

// ---------------------------------------------------------------------------
// LAN Image Upload & Client Agent HTTP API DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadInitRequest {
    pub image_id: String,
    pub name: String,
    pub file_ext: String, // "raw" | "vhdx" | "wim" | "esd"
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadInitResponse {
    pub upload_id: String,
    pub offset: u64,
    pub target_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadChunkResponse {
    pub ok: bool,
    pub received_offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadCompleteResponse {
    pub ok: bool,
    pub image_id: String,
    pub final_path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientStatusResponse {
    pub registered: bool,
    pub client: Option<ClientRecord>,
    pub shared_folder_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRegisterRequest {
    pub mac: String,
    pub station_number: u32,
    pub hostname: String,
    pub ip: String,
    pub group_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientHeartbeatRequest {
    pub mac: String,
    pub ip: String,
    pub hostname: String,
    #[serde(default)]
    pub rustdesk_id: Option<String>,
    pub hardware_info: ClientHardwareInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientPolicyResponse {
    pub registered: bool,
    pub client_id: Option<String>,
    pub station_number: Option<u32>,
    pub hostname: Option<String>,
    pub audio_volume: u8,
    pub display_resolution: String,
    pub disable_task_manager: bool,
    pub billing_lock_enabled: bool,
    pub shared_folder_enabled: bool,
    pub shared_folder_path: String,
    #[serde(default)]
    pub branding: BrandingConfig,
}

// ---------------------------------------------------------------------------
// IPC Protocol
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRequest {
    pub token: String,
    pub command: IpcCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ComponentAction {
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub config: ServerConfig,
    pub server_ip: String,
    pub agent_token: String,
    pub available_drives: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcCommand {
    Ping,
    GetStatus,
    GetLogs { max_lines: usize },
    ControlComponent {
        kind: ComponentKind,
        action: ComponentAction,
    },
    GetConfig,
    SaveConfig(ServerConfig),
    GetDisksConfig,
    SaveDisksConfig(disks_config::DisksConfigFile),
    GetServerHealth,
    GetStorageWarnings,
    GetWritebackStats,
    ListDrivers,
    DetectHardwareIds,
    ListClients,
    AddClient(ClientRecord),
    BulkAddClients(BulkAddRequest),
    UpdateClient(ClientRecord),
    DeleteClients { ids: Vec<String> },
    BatchAssignImage {
        ids: Vec<String>,
        image_id: String,
        restore_point_id: String,
    },
    SetSuperMode {
        client_id: String,
        enable: bool,
        restore_point_label: Option<String>,
    },
    ExportClientsCsv,
    ListImages,
    SetActiveImage { image_id: String },
    WakeClient { mac: String },
    ReportGameEvent(GameTelemetryEvent),
    ListGameEvents { max_items: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub error: Option<String>,
    pub payload: Option<IpcPayload>,
}

impl IpcResponse {
    pub fn ok(payload: IpcPayload) -> Self {
        Self {
            ok: true,
            error: None,
            payload: Some(payload),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            payload: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WritebackStatsSnapshot {
    pub active_volumes: u64,
    pub ram_bytes_used: u64,
    pub ssd_bytes_used: u64,
    pub evictions_to_ssd: u64,
    pub resets_total: u64,
    pub master_cache_bytes: u64,
    pub master_cache_hits: u64,
    pub master_cache_misses: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcPayload {
    Pong { timestamp: String },
    Status(ServiceStatus),
    Logs(Vec<String>),
    Config(ConfigSnapshot),
    DisksConfig {
        path: String,
        config: disks_config::DisksConfigFile,
    },
    ServerHealth(ServerHealthSnapshot),
    Warnings(Vec<String>),
    WritebackStats(WritebackStatsSnapshot),
    Drivers(Vec<DriverInfInfo>),
    HardwareDevices(Vec<DetectedHardwareDevice>),
    Clients(Vec<ClientRecord>),
    Message(String),
    Csv(String),
    Images(Vec<ImageInfo>),
    GameEvents(Vec<GameTelemetryEvent>),
}

pub fn load_ipc_token() -> Result<String, String> {
    let path = Path::new(TOKEN_FILE);
    let raw = fs::read_to_string(path).map_err(|e| {
        format!(
            "Gagal membaca token IPC dari {}: {} (pastikan service sudah berjalan)",
            TOKEN_FILE, e
        )
    })?;
    let token = raw.trim().to_string();
    if token.is_empty() {
        return Err(format!("Token IPC di {} kosong", TOKEN_FILE));
    }
    Ok(token)
}

pub fn encode_json_line<T: Serialize>(value: &T) -> Result<String, String> {
    let mut s = serde_json::to_string(value).map_err(|e| format!("Serialize error: {}", e))?;
    s.push('\n');
    Ok(s)
}

pub fn decode_json_line<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, String> {
    serde_json::from_str(line.trim()).map_err(|e| format!("Deserialize error: {}", e))
}

pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3_600;
    let mins = (rem % 3_600) / 60;
    let s = rem % 60;
    if days > 0 {
        format!("{}d {:02}:{:02}:{:02}", days, hours, mins, s)
    } else {
        format!("{:02}:{:02}:{:02}", hours, mins, s)
    }
}
