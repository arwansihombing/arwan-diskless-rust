//! Arwan Diskless Console — Unified All-in-One Control Center (Tahap 10).
//!
//! One clean desktop UI for everything: Setup Guide, Server Config (no manual JSON),
//! Service Component Controls, Clients, Images/Upload Launcher, Drivers, Server Health,
//! Playnite Telemetry, and Live Logs.

mod ipc_client;

use arwan_shared::{
    default_components,
    disks_config::{recommended_layout_lines, validate_disk_config, DiskRole, DisksConfigFile},
    format_uptime, BulkAddRequest, ClientRecord, ComponentAction, ConfigSnapshot,
    DetectedHardwareDevice, DhcpMode, DriverInfInfo, GameDiskConfig, GameTelemetryEvent, ImageInfo,
    ServerConfig, ServerHealthSnapshot, ServiceStatus, WritebackStatsSnapshot, APP_NAME,
    BRANDING_DIR, DATA_DIR, SERVICE_NAME,
};
use eframe::egui;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavTab {
    Dashboard,
    SetupGuide,
    Settings,
    DiskManagement,
    Clients,
    Images,
    Drivers,
    Health,
    Games,
    Logs,
}

enum UiEvent {
    Dashboard(Result<ipc_client::DashboardSnapshot, String>),
    Config(Result<ConfigSnapshot, String>),
    DisksConfig(Result<(String, DisksConfigFile), String>),
    Clients(Result<Vec<ClientRecord>, String>),
    Images(Result<Vec<ImageInfo>, String>),
    Drivers(Result<(Vec<DriverInfInfo>, Vec<DetectedHardwareDevice>), String>),
    Health(Result<ServerHealthSnapshot, String>),
    Games(Result<Vec<GameTelemetryEvent>, String>),
    ActionResult(Result<String, String>),
}

struct ConsoleApp {
    tab: NavTab,
    connected: bool,
    status: ServiceStatus,
    wb: Option<WritebackStatsSnapshot>,
    warnings: Vec<String>,
    logs: Vec<String>,
    last_error: Option<String>,
    action_feedback: Option<(bool, String)>,

    // Config & Setup state
    cfg_snapshot: Option<ConfigSnapshot>,
    cfg_edit: ServerConfig,
    cfg_dns_text: String,
    cfg_router_text: String,
    cfg_bind_ip_text: String,
    cfg_rd_relay_host: String,
    cfg_rd_relay_key: String,
    brand_wp_src: String,
    brand_ls_src: String,
    super_rp_label: String,
    show_token: bool,

    // Disk Management state (Settings -> Disk Management, dry-run JSON only)
    disks_cfg_path: String,
    disks_cfg: DisksConfigFile,
    health_info_drive: Option<String>,

    // Data tabs
    clients: Vec<ClientRecord>,
    selected_clients: HashSet<String>,
    images: Vec<ImageInfo>,
    drivers: Vec<DriverInfInfo>,
    hw_devices: Vec<DetectedHardwareDevice>,
    health: Option<ServerHealthSnapshot>,
    game_events: Vec<GameTelemetryEvent>,

    // Bulk add form
    bulk_start_station: String,
    bulk_count: String,
    bulk_prefix: String,
    bulk_start_ip: String,
    bulk_group: String,
    bulk_image_id: String,
    bulk_rp_id: String,
    bulk_nic: String,
    bulk_gpu: String,

    // Channels
    ev_rx: Receiver<UiEvent>,
    ev_tx: Sender<UiEvent>,
    poll_tx: Sender<()>,
}

fn find_rustdesk_exe(configured: Option<&str>) -> Option<String> {
    if let Some(p) = configured {
        let trimmed = p.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let candidates = [
        r"C:\Program Files\RustDesk\rustdesk.exe",
        r"C:\ArwanBuild\output\rustdesk.exe",
    ];
    for c in candidates {
        if Path::new(c).is_file() {
            return Some(c.to_string());
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = Path::new(&local_app)
            .join("Programs")
            .join("RustDesk")
            .join("rustdesk.exe");
        if p.is_file() {
            return Some(p.display().to_string());
        }
    }
    None
}

fn launch_rustdesk_connect(exe_opt: Option<&str>, target: &str) -> Result<String, String> {
    let Some(exe) = find_rustdesk_exe(exe_opt) else {
        return Err("RustDesk belum terpasang di server. Buka 'Panduan & Setup' -> klik 'Install RustDesk (winget)'.".to_string());
    };
    Command::new(&exe)
        .args(["--connect", target])
        .spawn()
        .map_err(|e| format!("Gagal membuka RustDesk: {}", e))?;
    Ok(format!("Membuka RustDesk ke {target}..."))
}

fn launch_sibling_exe(exe_name: &str) -> Result<String, String> {
    let mut candidates = Vec::new();
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            candidates.push(dir.join(exe_name));
        }
    }
    candidates.push(Path::new(r"C:\ArwanBuild\output").join(exe_name));

    for path in candidates {
        if path.is_file() {
            Command::new(&path)
                .spawn()
                .map_err(|e| format!("Gagal membuka {}: {}", path.display(), e))?;
            return Ok(format!("Membuka {}...", exe_name));
        }
    }
    Err(format!("{} tidak ditemukan di sebelah Console maupun C:\\ArwanBuild\\output\\", exe_name))
}

impl ConsoleApp {
    fn new(ctx: egui::Context) -> Self {
        let (ev_tx, ev_rx) = mpsc::channel::<UiEvent>();
        let (poll_tx, poll_rx) = mpsc::channel::<()>();

        let bg_tx = ev_tx.clone();
        let bg_ctx = ctx.clone();
        thread::spawn(move || loop {
            let res = ipc_client::fetch_dashboard();
            let _ = bg_tx.send(UiEvent::Dashboard(res));
            bg_ctx.request_repaint();
            let _ = poll_rx.recv_timeout(Duration::from_secs(2));
        });

        let app = Self {
            tab: NavTab::Dashboard,
            connected: false,
            status: ServiceStatus::default(),
            wb: None,
            warnings: Vec::new(),
            logs: Vec::new(),
            last_error: Some("Menghubungkan ke ArwanDisklessService...".to_string()),
            action_feedback: None,
            cfg_snapshot: None,
            cfg_edit: ServerConfig::default(),
            cfg_dns_text: "1.1.1.1, 8.8.8.8".to_string(),
            cfg_router_text: "192.168.8.1".to_string(),
            cfg_bind_ip_text: String::new(),
            cfg_rd_relay_host: String::new(),
            cfg_rd_relay_key: String::new(),
            brand_wp_src: String::new(),
            brand_ls_src: String::new(),
            super_rp_label: "Update-Game-Driver".to_string(),
            show_token: false,
            disks_cfg_path: r"config\disks.json".to_string(),
            disks_cfg: DisksConfigFile::default(),
            health_info_drive: None,
            clients: Vec::new(),
            selected_clients: HashSet::new(),
            images: Vec::new(),
            drivers: Vec::new(),
            hw_devices: Vec::new(),
            health: None,
            game_events: Vec::new(),
            bulk_start_station: "1".to_string(),
            bulk_count: "10".to_string(),
            bulk_prefix: "PC-".to_string(),
            bulk_start_ip: "192.168.8.101".to_string(),
            bulk_group: "Regular".to_string(),
            bulk_image_id: "default-master".to_string(),
            bulk_rp_id: "rp-base".to_string(),
            bulk_nic: "auto".to_string(),
            bulk_gpu: "auto".to_string(),
            ev_rx,
            ev_tx,
            poll_tx,
        };
        app.spawn_fetch_config(ctx.clone());
        app.spawn_fetch_disks_config(ctx.clone());
        app.spawn_fetch_clients(ctx.clone());
        app.spawn_fetch_images(ctx);
        app
    }

    fn spawn_fetch<F>(&self, ctx: egui::Context, f: F)
    where
        F: FnOnce() -> UiEvent + Send + 'static,
    {
        let tx = self.ev_tx.clone();
        thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    fn spawn_fetch_config(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::Config(ipc_client::fetch_config()));
    }
    fn spawn_fetch_disks_config(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::DisksConfig(ipc_client::fetch_disks_config()));
    }
    fn spawn_fetch_clients(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::Clients(ipc_client::fetch_clients()));
    }
    fn spawn_fetch_images(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::Images(ipc_client::fetch_images()));
    }
    fn spawn_fetch_drivers(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::Drivers(ipc_client::fetch_drivers()));
    }
    fn spawn_fetch_health(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::Health(ipc_client::fetch_server_health()));
    }
    fn spawn_fetch_games(&self, ctx: egui::Context) {
        self.spawn_fetch(ctx, || UiEvent::Games(ipc_client::fetch_game_events()));
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                UiEvent::Dashboard(Ok(snap)) => {
                    self.connected = true;
                    self.status = snap.status;
                    self.logs = snap.logs;
                    self.wb = snap.wb;
                    self.warnings = snap.warnings;
                    self.last_error = None;
                }
                UiEvent::Dashboard(Err(e)) => {
                    self.connected = false;
                    self.last_error = Some(e);
                }
                UiEvent::Config(Ok(cs)) => {
                    self.cfg_edit = cs.config.clone();
                    self.cfg_dns_text = cs.config.dhcp_dns.join(", ");
                    self.cfg_router_text = cs.config.dhcp_router.clone().unwrap_or_default();
                    self.cfg_bind_ip_text = cs.config.bind_ip.clone().unwrap_or_default();
                    self.cfg_rd_relay_host = cs.config.rustdesk_relay_host.clone().unwrap_or_default();
                    self.cfg_rd_relay_key = cs.config.rustdesk_relay_key.clone().unwrap_or_default();
                    self.cfg_snapshot = Some(cs);
                }
                UiEvent::Config(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::DisksConfig(Ok((path, cfg))) => {
                    self.disks_cfg_path = path;
                    self.disks_cfg = cfg;
                }
                UiEvent::DisksConfig(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::Clients(Ok(list)) => self.clients = list,
                UiEvent::Clients(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::Images(Ok(imgs)) => self.images = imgs,
                UiEvent::Images(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::Drivers(Ok((infs, devs))) => {
                    self.drivers = infs;
                    self.hw_devices = devs;
                }
                UiEvent::Drivers(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::Health(Ok(h)) => self.health = Some(h),
                UiEvent::Health(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::Games(Ok(g)) => self.game_events = g,
                UiEvent::Games(Err(e)) => self.action_feedback = Some((false, e)),
                UiEvent::ActionResult(Ok(msg)) => {
                    self.action_feedback = Some((true, msg));
                    let _ = self.poll_tx.send(());
                }
                UiEvent::ActionResult(Err(err)) => {
                    self.action_feedback = Some((false, err));
                }
            }
        }
    }

    fn kpi_card(ui: &mut egui::Ui, label: &str, value: &str, color: egui::Color32) {
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgb(30, 35, 44))
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_width(165.0);
                ui.label(egui::RichText::new(label).size(13.0).color(egui::Color32::from_rgb(170, 180, 195)));
                ui.add_space(2.0);
                ui.label(egui::RichText::new(value).size(20.0).strong().color(color));
            });
    }

    fn show_dashboard(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Dashboard");
        ui.add_space(8.0);

        // KPI strip
        ui.horizontal_wrapped(|ui| {
            let svc_col = if self.connected && self.status.running {
                egui::Color32::from_rgb(76, 217, 100)
            } else {
                egui::Color32::from_rgb(255, 99, 71)
            };
            Self::kpi_card(
                ui,
                "Service Utama",
                if self.connected && self.status.running { "RUNNING" } else { "TERPUTUS" },
                svc_col,
            );
            Self::kpi_card(
                ui,
                "Client Online / Total",
                &format!("{} / {}", self.status.clients_online, self.status.clients_total),
                egui::Color32::from_rgb(100, 195, 255),
            );
            Self::kpi_card(
                ui,
                "Uptime",
                &if self.connected { format_uptime(self.status.uptime_secs) } else { "-".to_string() },
                egui::Color32::from_rgb(235, 240, 245),
            );
            if let Some(wb) = &self.wb {
                let total_req = wb.master_cache_hits + wb.master_cache_misses;
                let hit_pct = if total_req > 0 {
                    (wb.master_cache_hits as f64 / total_req as f64) * 100.0
                } else {
                    0.0
                };
                Self::kpi_card(
                    ui,
                    "Master Cache Hit",
                    &format!("{hit_pct:.1}% ({}/{})", wb.master_cache_hits, total_req),
                    egui::Color32::from_rgb(140, 230, 170),
                );
            }
        });

        ui.add_space(12.0);

        if !self.warnings.is_empty() {
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(65, 46, 18))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 210, 90),
                            "Perhatian Storage & Kesehatan",
                        );
                        if ui.button("Atur di Pengaturan Server").clicked() {
                            self.tab = NavTab::Settings;
                            self.spawn_fetch_config(ctx.clone());
                        }
                    });
                    for w in &self.warnings {
                        ui.label(format!("• {}", w));
                    }
                });
            ui.add_space(12.0);
        }

        // Component controls
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("Layanan Jaringan (Kontrol Individual — Service Utama Tidak Pernah Stop)");
            ui.add_space(6.0);
            let comps = if self.status.components.is_empty() {
                default_components()
            } else {
                self.status.components.clone()
            };
            egui::Grid::new("comp_grid")
                .num_columns(4)
                .striped(true)
                .spacing([18.0, 8.0])
                .show(ui, |ui| {
                    ui.strong("Layanan");
                    ui.strong("Status");
                    ui.strong("Detail Live");
                    ui.strong("Kontrol");
                    ui.end_row();

                    for c in comps {
                        ui.label(c.kind.display_name());
                        let col = if c.running {
                            egui::Color32::from_rgb(76, 217, 100)
                        } else {
                            egui::Color32::from_rgb(255, 165, 80)
                        };
                        ui.colored_label(col, &c.state);
                        ui.label(&c.detail);
                        ui.horizontal(|ui| {
                            if ui.button("Start").clicked() {
                                let k = c.kind;
                                self.spawn_fetch(ctx.clone(), move || {
                                    UiEvent::ActionResult(ipc_client::control_component(k, ComponentAction::Start))
                                });
                            }
                            if ui.button("Stop").clicked() {
                                let k = c.kind;
                                self.spawn_fetch(ctx.clone(), move || {
                                    UiEvent::ActionResult(ipc_client::control_component(k, ComponentAction::Stop))
                                });
                            }
                            if ui.button("Restart").clicked() {
                                let k = c.kind;
                                self.spawn_fetch(ctx.clone(), move || {
                                    UiEvent::ActionResult(ipc_client::control_component(k, ComponentAction::Restart))
                                });
                            }
                        });
                        ui.end_row();
                    }
                });
        });

        ui.add_space(12.0);
        if let Some(wb) = &self.wb {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Write-back Volatil (RAM L1 + SSD L2)");
                ui.add_space(4.0);
                ui.label(format!(
                    "Volume Aktif: {}  |  RAM: {} KB  |  SSD Spill: {} KB (evict={})  |  Total Reset: {}",
                    wb.active_volumes,
                    wb.ram_bytes_used / 1024,
                    wb.ssd_bytes_used / 1024,
                    wb.evictions_to_ssd,
                    wb.resets_total
                ));
            });
        }
    }

    fn show_setup_guide(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Panduan & Setup Cepat");
        ui.label("Semua pengaturan & akses alat ada di sini — tidak perlu edit JSON atau perintah manual.");
        ui.add_space(10.0);

        let srv_ip = self
            .cfg_snapshot
            .as_ref()
            .map(|s| format!("{}:{}", s.server_ip, s.config.http_port))
            .unwrap_or_else(|| "Memuat...".to_string());
        let token = self
            .cfg_snapshot
            .as_ref()
            .map(|s| s.agent_token.clone())
            .unwrap_or_default();

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("Info Koneksi untuk PC Client & Image Tool");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Alamat Server (IP:Port):");
                ui.monospace(&srv_ip);
                if ui.button("Salin Alamat").clicked() {
                    ctx.copy_text(srv_ip.clone());
                    self.action_feedback = Some((true, format!("Alamat server disalin: {srv_ip}")));
                }
            });
            ui.horizontal(|ui| {
                ui.label("Agent / Upload Token:");
                if self.show_token {
                    ui.monospace(&token);
                } else {
                    ui.monospace("••••••••••••••••••••••••••••••••");
                }
                if ui.button(if self.show_token { "Sembunyikan" } else { "Tampilkan" }).clicked() {
                    self.show_token = !self.show_token;
                }
                if ui.button("Salin Token").clicked() {
                    ctx.copy_text(token.clone());
                    self.action_feedback = Some((true, "Token agent/upload disalin ke clipboard!".to_string()));
                }
            });
        });

        ui.add_space(10.0);

        // Step 1
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                let col = if self.connected { egui::Color32::from_rgb(76, 217, 100) } else { egui::Color32::from_rgb(255, 99, 71) };
                ui.colored_label(col, if self.connected { "[SIAP]" } else { "[BELUM]" });
                ui.strong("Langkah 1 — Service Server Aktif");
            });
            ui.label(format!("Service Windows '{}' berjalan otomatis 24/7 melayani DHCP, TFTP, HTTP, dan iSCSI.", SERVICE_NAME));
        });

        ui.add_space(8.0);

        // Step 2
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let no_warn = self.warnings.is_empty();
            ui.horizontal(|ui| {
                let col = if no_warn { egui::Color32::from_rgb(76, 217, 100) } else { egui::Color32::from_rgb(255, 190, 90) };
                ui.colored_label(col, if no_warn { "[SIAP]" } else { "[PERLU ATUR]" });
                ui.strong("Langkah 2 — Pilih SSD Terpisah (1 Disk = 1 Fungsi)");
            });
            ui.label("Tentukan SSD terpisah untuk Master Image, Write-back, Shared Folder, dan Game Disk (bisa lebih dari 1 SSD).");
            if ui.button("Buka Pengaturan Server").clicked() {
                self.tab = NavTab::Settings;
                self.spawn_fetch_config(ctx.clone());
            }
        });

        ui.add_space(8.0);

        // Step 3
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::from_rgb(100, 195, 255), "[TOOL]");
                ui.strong("Langkah 3 — Siapkan & Upload Image Windows 11");
            });
            ui.label("Gunakan Arwan Image Tool untuk capture SSD Windows 11, inject driver NIC/GPU, suntik startup iSCSI ke boot.wim, dan upload langsung ke server.");
            if ui.button("Buka Arwan Image Tool").clicked() {
                let res = launch_sibling_exe("arwan-image-tool.exe");
                self.action_feedback = Some((res.is_ok(), res.unwrap_or_else(|e| e)));
            }
        });

        ui.add_space(8.0);

        // Step 4
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.colored_label(egui::Color32::from_rgb(100, 195, 255), "[CLIENT]");
                ui.strong("Langkah 4 — Jalankan Arwan Client Agent di PC Client");
            });
            ui.label("Copy arwan-client-agent.exe ke PC client. Saat boot pertama kali, client bisa memilih nomor PC Station & Hostname sendiri, lalu otomatis kirim info hardware & event Playnite.");
            if ui.button("Buka Arwan Client Agent (Uji Lokal)").clicked() {
                let res = launch_sibling_exe("arwan-client-agent.exe");
                self.action_feedback = Some((res.is_ok(), res.unwrap_or_else(|e| e)));
            }
        });

        ui.add_space(8.0);

        // Step 5: RustDesk Companion
        let rd_exe = find_rustdesk_exe(self.cfg_edit.rustdesk_exe_path.as_deref());
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                let col = if rd_exe.is_some() { egui::Color32::from_rgb(76, 217, 100) } else { egui::Color32::from_rgb(255, 190, 90) };
                ui.colored_label(col, if rd_exe.is_some() { "[SIAP]" } else { "[OPSIONAL]" });
                ui.strong("Langkah 5 — RustDesk Remote View / Control (LAN)");
            });
            match rd_exe {
                Some(p) => {
                    ui.label(format!("RustDesk terdeteksi di: {p}. Tombol 'Remote' di menu Clients siap dipakai!"));
                }
                None => {
                    ui.label("RustDesk belum terpasang di server. Jalankan resmi sebagai Windows Service di client agar berjalan tenang di background (tanpa stealth rootkit & aman untuk Vanguard).");
                    if ui.button("Install RustDesk via winget").clicked() {
                        let tx = self.ev_tx.clone();
                        let c = ctx.clone();
                        thread::spawn(move || {
                            let res = Command::new("winget")
                                .args(["install", "--id", "RustDesk.RustDesk", "--exact", "--accept-package-agreements", "--accept-source-agreements"])
                                .output()
                                .map_err(|e| format!("Gagal jalankan winget: {}", e))
                                .and_then(|o| {
                                    if o.status.success() {
                                        Ok("RustDesk berhasil diinstal!".to_string())
                                    } else {
                                        Err(format!("winget exit {:?}: {}", o.status.code(), String::from_utf8_lossy(&o.stderr)))
                                    }
                                });
                            let _ = tx.send(UiEvent::ActionResult(res));
                            c.request_repaint();
                        });
                    }
                }
            }
        });
    }

    fn show_settings(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Pengaturan Server (Pengganti Edit config.json)");
        ui.add_space(6.0);

        let drives = self
            .cfg_snapshot
            .as_ref()
            .map(|s| s.available_drives.clone())
            .unwrap_or_default();

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("1. Jaringan & DHCP / PXE");
            ui.add_space(4.0);
            egui::Grid::new("cfg_net_grid").num_columns(2).spacing([18.0, 6.0]).show(ui, |ui| {
                ui.label("Mode DHCP:");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.cfg_edit.dhcp_mode, DhcpMode::Proxy, "Proxy (Aman bersama router)");
                    ui.selectable_value(&mut self.cfg_edit.dhcp_mode, DhcpMode::Full, "Full (DHCP Server penuh)");
                });
                ui.end_row();
                ui.label("Bind IP (kosong = auto):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_bind_ip_text).desired_width(220.0));
                ui.end_row();
                ui.label("DHCP Pool Start / End:");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.dhcp_pool_start).desired_width(140.0));
                    ui.label("s/d");
                    ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.dhcp_pool_end).desired_width(140.0));
                });
                ui.end_row();
                ui.label("Subnet Mask / Router:");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.dhcp_subnet_mask).desired_width(140.0));
                    ui.add(egui::TextEdit::singleline(&mut self.cfg_router_text).desired_width(140.0));
                });
                ui.end_row();
                ui.label("DNS (pisah koma):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_dns_text).desired_width(260.0));
                ui.end_row();
                ui.label("Bootfile UEFI (Secure Boot):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.boot_file_uefi).desired_width(220.0));
                ui.end_row();
            });
        });

        ui.add_space(10.0);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("2. Storage Terpisah (1 SSD = 1 Fungsi, Tanpa Campur Partisi/Folder)");
            ui.add_space(4.0);
            if !drives.is_empty() {
                ui.label(format!("Drive terdeteksi: {}", drives.join("  |  ")));
            }
            ui.add_space(4.0);
            egui::Grid::new("cfg_drv_grid").num_columns(2).spacing([18.0, 6.0]).show(ui, |ui| {
                ui.label("Master Image SSD (LUN 0):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.images_dir).desired_width(380.0));
                ui.end_row();
                ui.label("Write-back SSD (LUN 1):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.writeback_dir).desired_width(380.0));
                ui.end_row();
                ui.label("Shared Folder Disk:");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.shared_folder_dir).desired_width(380.0));
                ui.end_row();
                ui.label("Driver Repository Lokal:");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_edit.driver_repo_dir).desired_width(380.0));
                ui.end_row();
            });

            ui.add_space(8.0);
            ui.strong("Game Disk SSD (LUN 2, 3, ... — tambah sebanyak hardware mendukung)");
            let mut remove_idx: Option<usize> = None;
            for (idx, gd) in self.cfg_edit.game_disks.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut gd.enabled, "");
                    ui.label(format!("LUN {}:", gd.lun));
                    ui.add(egui::TextEdit::singleline(&mut gd.label).desired_width(120.0));
                    ui.add(egui::TextEdit::singleline(&mut gd.path).desired_width(300.0));
                    if ui.button("Hapus").clicked() {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(i) = remove_idx {
                self.cfg_edit.game_disks.remove(i);
            }
            if ui.button("+ Tambah Game Disk SSD").clicked() {
                let next_lun = self
                    .cfg_edit
                    .game_disks
                    .iter()
                    .map(|g| g.lun)
                    .max()
                    .unwrap_or(1)
                    + 1;
                self.cfg_edit.game_disks.push(GameDiskConfig {
                    id: format!("game-{next_lun}"),
                    label: format!("Game Disk #{}", next_lun - 1),
                    path: format!(r"F:\arwan-game-{}.raw", next_lun - 1),
                    lun: next_lun,
                    enabled: true,
                });
            }
        });

        ui.add_space(10.0);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("3. Cache & Performa");
            ui.horizontal(|ui| {
                ui.label("WB Volume (MB):");
                ui.add(egui::DragValue::new(&mut self.cfg_edit.writeback_size_mb).range(16..=65536));
                ui.add_space(16.0);
                ui.label("WB RAM/Client (MB):");
                ui.add(egui::DragValue::new(&mut self.cfg_edit.writeback_ram_cache_mb).range(4..=4096));
                ui.add_space(16.0);
                ui.label("Master RAM Cache (MB):");
                ui.add(egui::DragValue::new(&mut self.cfg_edit.master_ram_cache_mb).range(16..=65536));
            });
        });

        ui.add_space(10.0);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("4. RustDesk Self-Hosted LAN Server (hbbs / hbbr — Opsional Offline)");
            ui.add_space(4.0);
            egui::Grid::new("cfg_rd_grid").num_columns(2).spacing([18.0, 6.0]).show(ui, |ui| {
                ui.label("ID/Relay Host (hbbs IP):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_rd_relay_host).desired_width(260.0));
                ui.end_row();
                ui.label("Public Key (id_ed25519.pub):");
                ui.add(egui::TextEdit::singleline(&mut self.cfg_rd_relay_key).desired_width(420.0));
                ui.end_row();
            });
        });

        ui.add_space(10.0);

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("5. Tema & Wallpaper Seragam Client (Warnet Branding)");
            ui.add_space(4.0);
            ui.checkbox(&mut self.cfg_edit.branding.enabled, "Aktifkan sinkronisasi Wallpaper, Lock Screen & Tema ke semua client");
            ui.horizontal(|ui| {
                ui.label("Tema Windows:");
                ui.selectable_value(&mut self.cfg_edit.branding.dark_mode, true, "Dark Mode");
                ui.selectable_value(&mut self.cfg_edit.branding.dark_mode, false, "Light Mode");
                ui.label(format!("(Versi branding: v{})", self.cfg_edit.branding.version));
            });
            egui::Grid::new("cfg_brand_grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Wallpaper Sumber:");
                ui.add(egui::TextEdit::singleline(&mut self.brand_wp_src).desired_width(300.0));
                if ui.button("Pasang Wallpaper").clicked() {
                    let src = Path::new(self.brand_wp_src.trim());
                    if src.is_file() {
                        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("png");
                        let fname = format!("wallpaper.{ext}");
                        let _ = fs::create_dir_all(BRANDING_DIR);
                        let dst = Path::new(BRANDING_DIR).join(&fname);
                        match fs::copy(src, &dst) {
                            Ok(_) => {
                                self.cfg_edit.branding.wallpaper_file = fname;
                                self.cfg_edit.branding.version += 1;
                                self.action_feedback = Some((true, "Wallpaper disalin ke server! Klik 'Simpan Pengaturan' untuk mendorong ke semua client.".to_string()));
                            }
                            Err(e) => self.action_feedback = Some((false, format!("Gagal salin wallpaper: {e}"))),
                        }
                    } else {
                        self.action_feedback = Some((false, "File wallpaper tidak ditemukan.".to_string()));
                    }
                }
                ui.end_row();
                ui.label("Lock Screen Sumber:");
                ui.add(egui::TextEdit::singleline(&mut self.brand_ls_src).desired_width(300.0));
                if ui.button("Pasang Lock Screen").clicked() {
                    let src = Path::new(self.brand_ls_src.trim());
                    if src.is_file() {
                        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("png");
                        let fname = format!("lockscreen.{ext}");
                        let _ = fs::create_dir_all(BRANDING_DIR);
                        let dst = Path::new(BRANDING_DIR).join(&fname);
                        match fs::copy(src, &dst) {
                            Ok(_) => {
                                self.cfg_edit.branding.lockscreen_file = fname;
                                self.cfg_edit.branding.version += 1;
                                self.action_feedback = Some((true, "Lock Screen disalin ke server! Klik 'Simpan Pengaturan' untuk mendorong ke semua client.".to_string()));
                            }
                            Err(e) => self.action_feedback = Some((false, format!("Gagal salin lock screen: {e}"))),
                        }
                    } else {
                        self.action_feedback = Some((false, "File lock screen tidak ditemukan.".to_string()));
                    }
                }
                ui.end_row();
            });
            ui.label(format!(
                "Aktif saat ini: Wallpaper='{}' | LockScreen='{}'",
                if self.cfg_edit.branding.wallpaper_file.is_empty() { "-" } else { &self.cfg_edit.branding.wallpaper_file },
                if self.cfg_edit.branding.lockscreen_file.is_empty() { "-" } else { &self.cfg_edit.branding.lockscreen_file },
            ));
            ui.label("Catatan keamanan boot logo: untuk menjaga Secure Boot & Vanguard 100% aman, jangan ubah boot logo di winload.efi; gunakan OEM splash BIOS/UEFI motherboard + Lock Screen & Wallpaper seragam ini.");
        });

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if ui.button("Simpan Pengaturan").clicked() {
                let mut to_save = self.cfg_edit.clone();
                to_save.bind_ip = if self.cfg_bind_ip_text.trim().is_empty() {
                    None
                } else {
                    Some(self.cfg_bind_ip_text.trim().to_string())
                };
                to_save.dhcp_router = if self.cfg_router_text.trim().is_empty() {
                    None
                } else {
                    Some(self.cfg_router_text.trim().to_string())
                };
                to_save.rustdesk_relay_host = if self.cfg_rd_relay_host.trim().is_empty() {
                    None
                } else {
                    Some(self.cfg_rd_relay_host.trim().to_string())
                };
                to_save.rustdesk_relay_key = if self.cfg_rd_relay_key.trim().is_empty() {
                    None
                } else {
                    Some(self.cfg_rd_relay_key.trim().to_string())
                };
                to_save.dhcp_dns = self
                    .cfg_dns_text
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();

                self.spawn_fetch(ctx.clone(), move || {
                    UiEvent::ActionResult(ipc_client::save_config(to_save))
                });
            }
            if ui.button("Muat Ulang dari Disk").clicked() {
                self.spawn_fetch_config(ctx.clone());
            }
            if ui.button("Open Disk Management (config/disks.json)").clicked() {
                self.tab = NavTab::DiskManagement;
                self.spawn_fetch_disks_config(ctx.clone());
            }
        });
    }

    fn show_disk_management(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Settings -> Disk Management");
        ui.label("UI/UX role planning persisted strictly to config/disks.json. No diskpart, format, chkdsk, or data movement is executed.");
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label("State file:");
            ui.monospace(&self.disks_cfg_path);
            if self.disks_cfg.dry_run_only {
                ui.colored_label(
                    egui::Color32::from_rgb(255, 205, 86),
                    "[DRY-RUN STATE ONLY]",
                );
            }
        });
        ui.add_space(8.0);

        // Recommended Layout preview
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgb(26, 36, 46))
            .show(ui, |ui| {
                ui.strong("Recommended Layout");
                ui.add_space(4.0);
                for line in recommended_layout_lines() {
                    ui.label(format!("• {}", line));
                }
            });

        ui.add_space(10.0);

        // Detected physical volumes table with role dropdown
        let mut clicked_info_drive: Option<String> = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.strong("Detected Physical Volumes");
                ui.add_space(12.0);
                if ui.button("Refresh Volumes").clicked() {
                    self.spawn_fetch_disks_config(ctx.clone());
                }
            });
            ui.add_space(6.0);

            if self.disks_cfg.disks.is_empty() {
                ui.label("No volumes loaded yet. Click 'Refresh Volumes' or ensure the service is running.");
            } else {
                egui::ScrollArea::horizontal().show(ui, |ui| {
                    egui::Grid::new("disk_mgmt_grid")
                        .striped(true)
                        .num_columns(8)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            ui.strong("Drive");
                            ui.strong("Label");
                            ui.strong("Size (GB)");
                            ui.strong("Free (GB)");
                            ui.strong("FS");
                            ui.strong("Health");
                            ui.strong("Assigned Role");
                            ui.strong("LUN / Info");
                            ui.end_row();

                            for (idx, d) in self.disks_cfg.disks.iter_mut().enumerate() {
                                ui.monospace(&d.drive_letter);
                                ui.label(if d.label.is_empty() { "-" } else { &d.label });
                                ui.label(format!("{:.1}", d.size_gb));
                                ui.label(format!("{:.1}", d.free_gb));
                                ui.label(&d.file_system);

                                let is_healthy = d.health_status.eq_ignore_ascii_case("Healthy");
                                let h_col = if is_healthy {
                                    egui::Color32::from_rgb(76, 217, 100)
                                } else {
                                    egui::Color32::from_rgb(255, 190, 80)
                                };
                                ui.colored_label(h_col, &d.health_status);

                                egui::ComboBox::from_id_salt(format!("disk_role_{}_{}", idx, d.drive_letter))
                                    .selected_text(d.role.display_name())
                                    .show_ui(ui, |ui| {
                                        for role in [
                                            DiskRole::Unused,
                                            DiskRole::MasterImage,
                                            DiskRole::GameDisk,
                                            DiskRole::WriteBack,
                                            DiskRole::SharedFolder,
                                        ] {
                                            ui.selectable_value(&mut d.role, role, role.display_name());
                                        }
                                    });

                                ui.horizontal(|ui| {
                                    if d.role == DiskRole::GameDisk {
                                        let mut lun_val = d.lun.unwrap_or(2);
                                        ui.label("LUN");
                                        if ui
                                            .add(egui::DragValue::new(&mut lun_val).range(2..=63))
                                            .changed()
                                        {
                                            d.lun = Some(lun_val);
                                        }
                                    } else {
                                        d.lun = None;
                                        ui.label("-");
                                    }

                                    if !is_healthy {
                                        if ui.button("Info").clicked() {
                                            clicked_info_drive = Some(d.drive_letter.clone());
                                        }
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });
            }
        });

        if let Some(drv) = clicked_info_drive {
            if self.health_info_drive.as_deref() == Some(drv.as_str()) {
                self.health_info_drive = None;
            } else {
                self.health_info_drive = Some(drv);
            }
        }

        // Display-only suggested chkdsk command when Warning/Unhealthy Info is clicked
        if let Some(drv) = self.health_info_drive.clone() {
            ui.add_space(8.0);
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(58, 44, 20))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(255, 205, 86),
                            format!("Volume {} Health Warning — Suggested Admin Command (Display Only)", drv),
                        );
                        if ui.button("Close").clicked() {
                            self.health_info_drive = None;
                        }
                    });
                    ui.label("Run manually on the production server during maintenance if desired. This app NEVER executes chkdsk automatically:");
                    let cmd = format!("chkdsk {} /scan", drv);
                    ui.horizontal(|ui| {
                        ui.monospace(&cmd);
                        if ui.button("Copy Command").clicked() {
                            ctx.copy_text(cmd.clone());
                            self.action_feedback = Some((true, format!("Copied suggested command: {}", cmd)));
                        }
                    });
                });
        }

        ui.add_space(10.0);

        // Live validation feedback
        let validation = validate_disk_config(&self.disks_cfg);
        if !validation.errors.is_empty() {
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(65, 28, 28))
                .show(ui, |ui| {
                    ui.colored_label(egui::Color32::from_rgb(255, 160, 150), "Validation Errors (must fix before Apply):");
                    for e in &validation.errors {
                        ui.label(format!("• {}", e));
                    }
                });
            ui.add_space(6.0);
        }
        if !validation.warnings.is_empty() {
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(58, 44, 20))
                .show(ui, |ui| {
                    ui.colored_label(egui::Color32::from_rgb(255, 210, 90), "Warnings:");
                    for w in &validation.warnings {
                        ui.label(format!("• {}", w));
                    }
                });
            ui.add_space(6.0);
        }

        ui.checkbox(
            &mut self.disks_cfg.dry_run_only,
            "Dry-run / state-only mode (recommended on development workstations)",
        );
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.add_enabled_ui(validation.valid, |ui| {
                if ui.button("Apply (Save config/disks.json Only)").clicked() {
                    let to_save = self.disks_cfg.clone();
                    self.spawn_fetch(ctx.clone(), move || {
                        UiEvent::ActionResult(ipc_client::save_disks_config(to_save))
                    });
                }
            });
            if ui.button("Reload config/disks.json").clicked() {
                self.spawn_fetch_disks_config(ctx.clone());
            }
            if !self.disks_cfg.last_updated.is_empty() {
                ui.label(format!("Last updated: {}", self.disks_cfg.last_updated));
            }
        });
    }

    fn show_clients(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Manajemen Client");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                self.spawn_fetch_clients(ctx.clone());
            }
            if ui.button("Export CSV").clicked() {
                let c = ctx.clone();
                self.spawn_fetch(c, || match ipc_client::export_clients_csv() {
                    Ok(csv) => {
                        let out = format!(r"{}\clients-export.csv", DATA_DIR);
                        match fs::write(&out, csv) {
                            Ok(()) => UiEvent::ActionResult(Ok(format!("CSV tersimpan ke {}", out))),
                            Err(e) => UiEvent::ActionResult(Err(format!("Gagal tulis CSV: {}", e))),
                        }
                    }
                    Err(e) => UiEvent::ActionResult(Err(e)),
                });
            }
            let sel_count = self.selected_clients.len();
            if sel_count > 0 {
                if ui.button(format!("Batch Set Image ({})", sel_count)).clicked() {
                    let ids: Vec<String> = self.selected_clients.iter().cloned().collect();
                    let img = self.bulk_image_id.clone();
                    let rp = self.bulk_rp_id.clone();
                    let tx = self.ev_tx.clone();
                    let c = ctx.clone();
                    thread::spawn(move || {
                        let res = ipc_client::batch_assign_image(ids, img, rp);
                        let _ = tx.send(UiEvent::ActionResult(res));
                        let _ = tx.send(UiEvent::Clients(ipc_client::fetch_clients()));
                        c.request_repaint();
                    });
                }
                if ui.button(format!("Hapus Terpilih ({})", sel_count)).clicked() {
                    let ids: Vec<String> = self.selected_clients.iter().cloned().collect();
                    self.selected_clients.clear();
                    let tx = self.ev_tx.clone();
                    let c = ctx.clone();
                    thread::spawn(move || {
                        let res = ipc_client::delete_clients(ids);
                        let _ = tx.send(UiEvent::ActionResult(res));
                        let _ = tx.send(UiEvent::Clients(ipc_client::fetch_clients()));
                        c.request_repaint();
                    });
                }
            }
        });

        ui.add_space(8.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong("Bulk Add Client");
            egui::Grid::new("bulk_grid").num_columns(6).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Mulai No:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_start_station).desired_width(60.0));
                ui.label("Jumlah:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_count).desired_width(60.0));
                ui.label("Prefix:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_prefix).desired_width(80.0));
                ui.end_row();
                ui.label("IP Awal:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_start_ip).desired_width(140.0));
                ui.label("Group:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_group).desired_width(100.0));
                ui.label("Image ID:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_image_id).desired_width(130.0));
                ui.end_row();
                ui.label("Restore Pt:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_rp_id).desired_width(110.0));
                ui.label("NIC Profile:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_nic).desired_width(100.0));
                ui.label("GPU Profile:");
                ui.add(egui::TextEdit::singleline(&mut self.bulk_gpu).desired_width(100.0));
                ui.end_row();
            });
            ui.add_space(4.0);
            if ui.button("Tambah Client Massal").clicked() {
                let req = BulkAddRequest {
                    start_station: self.bulk_start_station.parse().unwrap_or(1),
                    count: self.bulk_count.parse().unwrap_or(1),
                    hostname_prefix: self.bulk_prefix.clone(),
                    start_ip: self.bulk_start_ip.clone(),
                    group_name: self.bulk_group.clone(),
                    image_id: self.bulk_image_id.clone(),
                    restore_point_id: self.bulk_rp_id.clone(),
                    pnp_nic_profile: self.bulk_nic.clone(),
                    pnp_gpu_profile: self.bulk_gpu.clone(),
                    mac_list: Vec::new(),
                };
                let tx = self.ev_tx.clone();
                let c = ctx.clone();
                thread::spawn(move || {
                    let res = ipc_client::bulk_add_clients(req);
                    let _ = tx.send(UiEvent::ActionResult(res));
                    let _ = tx.send(UiEvent::Clients(ipc_client::fetch_clients()));
                    c.request_repaint();
                });
            }
        });

        ui.add_space(8.0);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("Label Restore Point (saat Selesai Super Mode):");
            ui.add(egui::TextEdit::singleline(&mut self.super_rp_label).desired_width(220.0));
        });
        ui.add_space(6.0);
        let mut pending_remote: Option<String> = None;
        let mut pending_wol: Option<String> = None;
        let mut pending_super: Option<(String, bool)> = None;
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("clients_table").striped(true).num_columns(10).spacing([14.0, 6.0]).show(ui, |ui| {
                ui.strong("Sel");
                ui.strong("Hostname");
                ui.strong("MAC");
                ui.strong("IP");
                ui.strong("Group");
                ui.strong("Status");
                ui.strong("Image / RP");
                ui.strong("NIC / GPU");
                ui.strong("Super");
                ui.strong("Aksi");
                ui.end_row();

                for cl in &self.clients {
                    let mut checked = self.selected_clients.contains(&cl.id);
                    if ui.checkbox(&mut checked, "").changed() {
                        if checked {
                            self.selected_clients.insert(cl.id.clone());
                        } else {
                            self.selected_clients.remove(&cl.id);
                        }
                    }
                    ui.label(&cl.hostname);
                    ui.monospace(if cl.mac.is_empty() { "-" } else { &cl.mac });
                    ui.monospace(&cl.ip);
                    ui.label(&cl.group_name);
                    ui.label(&cl.boot_status);
                    ui.label(format!("{} / {}", cl.image_id, cl.restore_point_id));
                    ui.label(format!("{} / {}", cl.pnp_nic_profile, cl.pnp_gpu_profile));
                    ui.label(if cl.super_mode { "YA" } else { "Tidak" });
                    ui.horizontal(|ui| {
                        if ui.button("WoL").clicked() {
                            pending_wol = Some(cl.mac.clone());
                        }
                        if ui.button("Remote").clicked() {
                            pending_remote = Some(cl.rustdesk_id.clone().unwrap_or_else(|| cl.ip.clone()));
                        }
                        if cl.super_mode {
                            if ui.button("Selesai & RP").clicked() {
                                pending_super = Some((cl.id.clone(), false));
                            }
                        } else if ui.button("Super ON").clicked() {
                            pending_super = Some((cl.id.clone(), true));
                        }
                    });
                    ui.end_row();
                }
            });
        });
        if let Some(mac) = pending_wol {
            self.spawn_fetch(ctx.clone(), move || {
                UiEvent::ActionResult(ipc_client::wake_client(mac))
            });
        }
        if let Some(target) = pending_remote {
            let res = launch_rustdesk_connect(self.cfg_edit.rustdesk_exe_path.as_deref(), &target);
            self.action_feedback = Some((res.is_ok(), res.unwrap_or_else(|e| e)));
        }
        if let Some((cid, enable)) = pending_super {
            let rp_lbl = if enable { None } else { Some(self.super_rp_label.clone()) };
            let tx = self.ev_tx.clone();
            let c = ctx.clone();
            thread::spawn(move || {
                let res = ipc_client::set_super_mode(cid, enable, rp_lbl);
                let _ = tx.send(UiEvent::ActionResult(res));
                let _ = tx.send(UiEvent::Clients(ipc_client::fetch_clients()));
                let _ = tx.send(UiEvent::Images(ipc_client::fetch_images()));
                c.request_repaint();
            });
        }
    }

    fn show_images(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Images & Restore Points");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Refresh").clicked() {
                self.spawn_fetch_images(ctx.clone());
            }
            if ui.button("Buka Image Tool (Capture / Upload / WinPE / Driver)").clicked() {
                let res = launch_sibling_exe("arwan-image-tool.exe");
                self.action_feedback = Some((res.is_ok(), res.unwrap_or_else(|e| e)));
            }
        });
        ui.add_space(6.0);
        egui::Frame::group(ui.style())
            .fill(egui::Color32::from_rgb(28, 38, 48))
            .show(ui, |ui| {
                ui.strong("Tips Kompresi Nyata (Agar Upload Cepat & Boot Tetap Kencang)");
                ui.label("• Upload Client → Server: otomatis memakai kompresi adaptif gzip per-chunk (hemat 40–99% pada ruang kosong/nol) & DISM /Compress:fast.");
                ui.label("• Boot Live 60 Client (iSCSI LUN 0): biarkan master image tidak terkompresi di NVMe + aktifkan Master RAM Read Cache besar (menghindari beban CPU dekompresi saat boot storm).");
            });
        ui.add_space(8.0);
        let has_active = self.images.iter().any(|i| i.active);
        if !has_active {
            egui::Frame::group(ui.style())
                .fill(egui::Color32::from_rgb(65, 42, 18))
                .show(ui, |ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(255, 205, 86),
                        "⚠ No active master image — clients will not boot. Click \"Set Active\" on the image to serve.",
                    );
                });
            ui.add_space(8.0);
        }

        let mut pending_set_active: Option<String> = None;
        for img in &self.images {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(format!("{} [{}]", img.name, img.os_family));
                    if img.active {
                        ui.colored_label(egui::Color32::from_rgb(76, 217, 100), "[Active]");
                    } else {
                        ui.label("[Available]");
                    }
                    ui.add_space(12.0);
                    ui.add_enabled_ui(!img.active, |ui| {
                        if ui.button("Set Active").clicked() {
                            pending_set_active = Some(img.id.clone());
                        }
                    });
                });
                ui.label(format!("ID: {} | Path: {}", img.id, img.file_path));
                ui.label(format!("Ukuran: {} MB | Publish: {}", img.size_bytes / (1024 * 1024), img.published_at));
                for rp in &img.restore_points {
                    ui.label(format!("  • {} ({}) — {} [{}]", rp.label, rp.id, rp.note, rp.created_at));
                }
            });
            ui.add_space(8.0);
        }
        if let Some(image_id) = pending_set_active {
            let tx = self.ev_tx.clone();
            let c = ctx.clone();
            thread::spawn(move || {
                match ipc_client::set_active_image(image_id.clone()) {
                    Ok(imgs) => {
                        let _ = tx.send(UiEvent::Images(Ok(imgs)));
                        let _ = tx.send(UiEvent::ActionResult(Ok(format!(
                            "Active master image set to '{}'. Restart ArwanDisklessService so iSCSI LUN 0 serves it.",
                            image_id
                        ))));
                    }
                    Err(e) => {
                        let _ = tx.send(UiEvent::ActionResult(Err(e)));
                    }
                }
                c.request_repaint();
            });
        }
    }

    fn show_drivers(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Repository Driver Lokal (NIC / GPU)");
        ui.add_space(6.0);
        if ui.button("Scan Repository & Deteksi PCI HWID").clicked() {
            self.spawn_fetch_drivers(ctx.clone());
        }
        ui.add_space(8.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!("INF Tersedia ({})", self.drivers.len()));
            if self.drivers.is_empty() {
                ui.label(r"Belum ada INF di C:\ProgramData\ArwanDiskless\drivers\{nic,gpu}.");
            } else {
                egui::Grid::new("drv_repo_grid").striped(true).num_columns(5).spacing([16.0, 6.0]).show(ui, |ui| {
                    ui.strong("INF"); ui.strong("Kategori"); ui.strong("Vendor"); ui.strong("CAT"); ui.strong("HWID"); ui.end_row();
                    for d in &self.drivers {
                        ui.label(&d.file_name);
                        ui.label(if d.boot_critical { format!("{} (BOOT-CRITICAL)", d.category) } else { d.category.clone() });
                        ui.label(&d.provider);
                        ui.label(if d.has_catalog_cat { "ADA" } else { "HILANG" });
                        ui.label(d.hardware_ids.len().to_string());
                        ui.end_row();
                    }
                });
            }
        });
        ui.add_space(10.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!("PCI Hardware ID Terdeteksi ({})", self.hw_devices.len()));
            egui::Grid::new("hw_grid").striped(true).num_columns(4).spacing([16.0, 6.0]).show(ui, |ui| {
                ui.strong("Class"); ui.strong("Device"); ui.strong("PCI HWID"); ui.strong("INF Cocok"); ui.end_row();
                for dev in &self.hw_devices {
                    ui.label(&dev.class_name);
                    ui.label(&dev.friendly_name);
                    ui.monospace(&dev.pci_hw_id);
                    match &dev.matched_inf {
                        Some(inf) => ui.colored_label(egui::Color32::from_rgb(76, 217, 100), inf),
                        None => ui.colored_label(egui::Color32::from_rgb(255, 190, 90), "Belum ada"),
                    };
                    ui.end_row();
                }
            });
        });
    }

    fn show_health(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Kesehatan Hardware Server");
        ui.add_space(6.0);
        if ui.button("Scan Ulang Hardware (CPU / RAM / Disk / SMART / Voltage)").clicked() {
            self.spawn_fetch_health(ctx.clone());
        }
        ui.add_space(8.0);
        if let Some(h) = &self.health {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong(format!("{} — {} ({})", h.hostname, h.os_name, h.collected_at));
                ui.label(format!("CPU: {} ({} cores) — Usage: {:.1}%", h.cpu_brand, h.cpu_cores, h.cpu_usage_percent));
                ui.label(format!("RAM: {} / {} MB ({:.1}%) | Tersedia: {} MB | Proses: {}", h.ram_used_mb, h.ram_total_mb, h.ram_used_percent, h.ram_available_mb, h.process_count));
                ui.label(format!("Thermal Zones: {}", if h.thermal_zones.is_empty() { "-".to_string() } else { h.thermal_zones.join(", ") }));
                ui.label(format!("Voltage: {}", h.voltage_status));
            });
            ui.add_space(8.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Kesehatan Disk & Role Storage");
                egui::Grid::new("health_disks").striped(true).num_columns(6).spacing([14.0, 6.0]).show(ui, |ui| {
                    ui.strong("Drive"); ui.strong("Role"); ui.strong("Media/Bus"); ui.strong("Disk/Vol"); ui.strong("Free/Total GB"); ui.strong("SMART"); ui.end_row();
                    for d in &h.disks {
                        ui.label(&d.mount_point);
                        ui.label(&d.role);
                        ui.label(format!("{} / {}", d.media_type, d.bus_type));
                        let ok = d.health_status.eq_ignore_ascii_case("Healthy") && d.volume_health_status.eq_ignore_ascii_case("Healthy");
                        let col = if ok { egui::Color32::from_rgb(76, 217, 100) } else { egui::Color32::from_rgb(255, 110, 90) };
                        ui.colored_label(col, format!("{} / {}", d.health_status, d.volume_health_status));
                        ui.label(format!("{:.1} / {:.1}", d.available_gb, d.total_gb));
                        ui.label(&d.smart_status);
                        ui.end_row();
                    }
                });
            });
        } else {
            ui.label("Klik tombol di atas untuk memuat snapshot kesehatan hardware.");
        }
    }

    fn show_games(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("Playnite / Game Telemetry");
        ui.add_space(6.0);
        if ui.button("Refresh Event").clicked() {
            self.spawn_fetch_games(ctx.clone());
        }
        ui.add_space(8.0);
        if self.game_events.is_empty() {
            ui.label("(Belum ada event game/crash — terisi otomatis saat Arwan Client Agent aktif di PC client)");
        } else {
            egui::Grid::new("games_grid").striped(true).num_columns(5).spacing([16.0, 6.0]).show(ui, |ui| {
                ui.strong("Waktu"); ui.strong("Client"); ui.strong("Game"); ui.strong("Event"); ui.strong("Detail"); ui.end_row();
                for ev in &self.game_events {
                    ui.monospace(&ev.timestamp);
                    ui.label(&ev.client_id);
                    ui.label(&ev.game_name);
                    ui.label(&ev.event_kind);
                    ui.label(&ev.detail);
                    ui.end_row();
                }
            });
        }
    }

    fn show_logs(&mut self, ui: &mut egui::Ui) {
        ui.heading("Log Service");
        ui.add_space(6.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                for line in &self.logs {
                    ui.monospace(line);
                }
            });
        });
    }
}

impl eframe::App for ConsoleApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();

        // Left sidebar navigation
        egui::SidePanel::left("sidebar_nav")
            .resizable(false)
            .exact_width(210.0)
            .show(ctx, |ui| {
                ui.add_space(10.0);
                ui.heading(APP_NAME);
                ui.add_space(4.0);
                if self.connected {
                    ui.colored_label(egui::Color32::from_rgb(76, 217, 100), "● Service Terhubung");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(255, 99, 71), "● Service Terputus");
                }
                ui.add_space(14.0);
                ui.separator();
                ui.add_space(8.0);

                let nav_items = [
                    (NavTab::Dashboard, "Dashboard"),
                    (NavTab::SetupGuide, "Panduan & Setup"),
                    (NavTab::Settings, "Pengaturan Server"),
                    (NavTab::DiskManagement, "Disk Management"),
                    (NavTab::Clients, "Clients"),
                    (NavTab::Images, "Images & Upload"),
                    (NavTab::Drivers, "Drivers (NIC/GPU)"),
                    (NavTab::Health, "Server Health"),
                    (NavTab::Games, "Playnite / Games"),
                    (NavTab::Logs, "Logs"),
                ];

                for (tab, label) in nav_items {
                    let selected = self.tab == tab;
                    if ui.add_sized([190.0, 32.0], egui::SelectableLabel::new(selected, label)).clicked() {
                        self.tab = tab;
                        match tab {
                            NavTab::Dashboard => { let _ = self.poll_tx.send(()); }
                            NavTab::SetupGuide | NavTab::Settings => self.spawn_fetch_config(ctx.clone()),
                            NavTab::DiskManagement => self.spawn_fetch_disks_config(ctx.clone()),
                            NavTab::Clients => self.spawn_fetch_clients(ctx.clone()),
                            NavTab::Images => self.spawn_fetch_images(ctx.clone()),
                            NavTab::Drivers => self.spawn_fetch_drivers(ctx.clone()),
                            NavTab::Health => self.spawn_fetch_health(ctx.clone()),
                            NavTab::Games => self.spawn_fetch_games(ctx.clone()),
                            NavTab::Logs => { let _ = self.poll_tx.send(()); }
                        }
                    }
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(8.0);
                    ui.label(egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).size(13.0));
                    if ui.add_sized([190.0, 28.0], egui::Button::new("Refresh Data")).clicked() {
                        let _ = self.poll_tx.send(());
                    }
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(err) = &self.last_error {
                egui::Frame::group(ui.style()).fill(egui::Color32::from_rgb(65, 28, 28)).show(ui, |ui| {
                    ui.colored_label(egui::Color32::from_rgb(255, 180, 170), format!("Koneksi: {}", err));
                });
                ui.add_space(8.0);
            }
            if let Some((ok, msg)) = &self.action_feedback {
                let col = if *ok {
                    egui::Color32::from_rgb(76, 217, 100)
                } else {
                    egui::Color32::from_rgb(255, 110, 90)
                };
                ui.colored_label(col, msg);
                ui.add_space(6.0);
            }

            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                NavTab::Dashboard => self.show_dashboard(ui, ctx),
                NavTab::SetupGuide => self.show_setup_guide(ui, ctx),
                NavTab::Settings => self.show_settings(ui, ctx),
                NavTab::DiskManagement => self.show_disk_management(ui, ctx),
                NavTab::Clients => self.show_clients(ui, ctx),
                NavTab::Images => self.show_images(ui, ctx),
                NavTab::Drivers => self.show_drivers(ui, ctx),
                NavTab::Health => self.show_health(ui, ctx),
                NavTab::Games => self.show_games(ui, ctx),
                NavTab::Logs => self.show_logs(ui),
            });
        });
    }
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(20, 24, 30);
    visuals.window_fill = egui::Color32::from_rgb(24, 28, 36);
    visuals.override_text_color = Some(egui::Color32::from_rgb(235, 240, 245));
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));
    style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(22.0));
    style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(14.0));
    style.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(14.0));
    ctx.set_style(style);
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Arwan Diskless Console")
            .with_inner_size([1240.0, 760.0])
            .with_min_inner_size([880.0, 560.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Arwan Diskless Console",
        options,
        Box::new(|cc| {
            configure_fonts_and_style(&cc.egui_ctx);
            Ok(Box::new(ConsoleApp::new(cc.egui_ctx.clone())))
        }),
    )
}
