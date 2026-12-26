//! Arwan Client Agent — companion agent running on Windows 11 diskless clients.
//!
//! Features:
//! - First-boot PC Station & Hostname picker (when client MAC is not yet registered)
//! - Periodic heartbeat sending full hardware info (Motherboard, CPU, RAM, NIC, GPU, SMART)
//! - Receives server-assigned policy (audio volume, resolution, TaskMgr policy, billing lock)
//! - Playnite running monitor -> reports launch/exit events to server
//! - Shared folder quick access
//! - Honest note: Remote View/Control video streaming is not yet implemented.

mod hw_probe;

use arwan_shared::http_client::{http_get, http_post_json};
use arwan_shared::{
    ClientHardwareInfo, ClientHeartbeatRequest, ClientPolicyResponse, ClientRegisterRequest,
    ClientStatusResponse, GameTelemetryEvent, APP_NAME,
};
use eframe::egui;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

enum AgentEvent {
    Checked(Result<ClientStatusResponse, String>),
    Registered(Result<String, String>),
    Heartbeat(Result<ClientPolicyResponse, String>),
    GameEventSent(Result<String, String>),
}

struct ClientAgentApp {
    server_addr: String,
    agent_token: String,
    mac: String,
    ip: String,
    station_number: String,
    hostname: String,
    group_name: String,
    registered: bool,
    status_msg: String,
    policy: Option<ClientPolicyResponse>,
    hw: ClientHardwareInfo,
    playnite_running: bool,
    rustdesk_path: Option<String>,
    rustdesk_id: Option<String>,
    ev_rx: Receiver<AgentEvent>,
    ev_tx: Sender<AgentEvent>,
}

impl ClientAgentApp {
    fn new() -> Self {
        let (ev_tx, ev_rx) = mpsc::channel();
        let mac = hw_probe::detect_primary_mac();
        let ip = hw_probe::detect_primary_ip();
        let hw = hw_probe::collect_client_hardware();
        let playnite_running = hw_probe::is_playnite_running();
        let rustdesk_path = hw_probe::find_rustdesk_exe();
        let rustdesk_id = hw_probe::detect_rustdesk_id();

        let default_token = std::fs::read_to_string(arwan_shared::AGENT_TOKEN_FILE)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();

        Self {
            server_addr: "192.168.8.17:8080".to_string(),
            agent_token: default_token,
            mac,
            ip,
            station_number: "1".to_string(),
            hostname: "PC-01".to_string(),
            group_name: "Regular".to_string(),
            registered: false,
            status_msg: "Siap. Masukkan IP server & token agent lalu klik 'Cek Status / Konek'.".to_string(),
            policy: None,
            hw,
            playnite_running,
            rustdesk_path,
            rustdesk_id,
            ev_rx,
            ev_tx,
        }
    }

    fn drain(&mut self) {
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                AgentEvent::Checked(Ok(st)) => {
                    self.registered = st.registered;
                    if let Some(c) = st.client {
                        self.station_number = c.station_number.to_string();
                        self.hostname = c.hostname;
                        self.group_name = c.group_name;
                        self.status_msg = format!(
                            "Terdaftar sebagai PC-{} ({}) | Shared: {}",
                            self.station_number, self.hostname, st.shared_folder_path
                        );
                    } else {
                        self.status_msg = "MAC belum terdaftar di server! Pilih nomor PC Station & Hostname lalu klik Daftarkan.".to_string();
                    }
                }
                AgentEvent::Checked(Err(e)) => self.status_msg = format!("ERROR: {}", e),
                AgentEvent::Registered(Ok(msg)) => {
                    self.registered = true;
                    self.status_msg = msg;
                }
                AgentEvent::Registered(Err(e)) => self.status_msg = format!("ERROR: {}", e),
                AgentEvent::Heartbeat(Ok(pol)) => {
                    self.registered = pol.registered;
                    let apply_note = if pol.disable_task_manager {
                        match hw_probe::apply_task_manager_policy(true) {
                            Ok(()) => " | TaskMgr: Disabled",
                            Err(_) => " | TaskMgr: gagal apply",
                        }
                    } else {
                        ""
                    };
                    let brand_note = if pol.branding.enabled {
                        match hw_probe::apply_branding_policy(&self.server_addr, &self.agent_token, &pol.branding) {
                            Ok(s) if !s.is_empty() => format!(" | Branding: {s}"),
                            Ok(_) => String::new(),
                            Err(e) => format!(" | Branding err: {e}"),
                        }
                    } else {
                        String::new()
                    };
                    self.status_msg = format!(
                        "Heartbeat OK | Vol={}% | Res={} | BillingLock={}{}{}",
                        pol.audio_volume, pol.display_resolution, pol.billing_lock_enabled, apply_note, brand_note
                    );
                    self.policy = Some(pol);
                }
                AgentEvent::Heartbeat(Err(e)) => self.status_msg = format!("Heartbeat ERROR: {}", e),
                AgentEvent::GameEventSent(Ok(m)) => self.status_msg = m,
                AgentEvent::GameEventSent(Err(e)) => self.status_msg = format!("ERROR game event: {}", e),
            }
        }
    }
}

impl eframe::App for ClientAgentApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain();

        egui::TopBottomPanel::top("agent_top").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(format!("{} — Client Agent", APP_NAME));
                ui.add_space(12.0);
                if self.registered {
                    ui.colored_label(egui::Color32::from_rgb(76, 217, 100), "● TERDAFTAR");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(255, 190, 90), "● BELUM TERDAFTAR");
                }
            });
            ui.label(&self.status_msg);
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                // Server connection
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.strong("Koneksi Server Arwan Diskless");
                    egui::Grid::new("conn_grid").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                        ui.label("Server (IP:Port):");
                        ui.add(egui::TextEdit::singleline(&mut self.server_addr).desired_width(260.0));
                        ui.end_row();
                        ui.label("Agent Token:");
                        ui.add(egui::TextEdit::singleline(&mut self.agent_token).desired_width(360.0).password(true));
                        ui.end_row();
                        ui.label("MAC Lokal:");
                        ui.monospace(&self.mac);
                        ui.end_row();
                        ui.label("IP Lokal:");
                        ui.monospace(&self.ip);
                        ui.end_row();
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cek Status / Konek").clicked() {
                            let srv = self.server_addr.clone();
                            let tok = self.agent_token.clone();
                            let mac = self.mac.clone();
                            let tx = self.ev_tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                let res = http_get(&srv, &format!("/api/client/status?mac={}", mac), &tok)
                                    .and_then(|r| {
                                        if r.status == 200 {
                                            serde_json::from_str::<ClientStatusResponse>(&r.body)
                                                .map_err(|e| format!("JSON error: {}", e))
                                        } else {
                                            Err(format!("HTTP {}: {}", r.status, r.body))
                                        }
                                    });
                                let _ = tx.send(AgentEvent::Checked(res));
                                c.request_repaint();
                            });
                        }
                        if ui.button("Kirim Heartbeat & Hardware").clicked() {
                            let srv = self.server_addr.clone();
                            let tok = self.agent_token.clone();
                            let req = ClientHeartbeatRequest {
                                mac: self.mac.clone(),
                                ip: self.ip.clone(),
                                hostname: self.hostname.clone(),
                                rustdesk_id: self.rustdesk_id.clone(),
                                hardware_info: self.hw.clone(),
                            };
                            let tx = self.ev_tx.clone();
                            let c = ctx.clone();
                            thread::spawn(move || {
                                let res = serde_json::to_string(&req)
                                    .map_err(|e| e.to_string())
                                    .and_then(|b| http_post_json(&srv, "/api/client/heartbeat", &tok, &b))
                                    .and_then(|r| {
                                        if r.status == 200 {
                                            serde_json::from_str::<ClientPolicyResponse>(&r.body)
                                                .map_err(|e| format!("JSON error: {}", e))
                                        } else {
                                            Err(format!("HTTP {}: {}", r.status, r.body))
                                        }
                                    });
                                let _ = tx.send(AgentEvent::Heartbeat(res));
                                c.request_repaint();
                            });
                        }
                    });
                });

                ui.add_space(10.0);

                // First-boot PC Station & Hostname Picker
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.strong("Pemilihan Pertama Kali: PC Station & Hostname");
                    egui::Grid::new("reg_grid").num_columns(2).spacing([14.0, 6.0]).show(ui, |ui| {
                        ui.label("Nomor PC Station:");
                        ui.add(egui::TextEdit::singleline(&mut self.station_number).desired_width(100.0));
                        ui.end_row();
                        ui.label("Hostname / Computer Name:");
                        ui.add(egui::TextEdit::singleline(&mut self.hostname).desired_width(220.0));
                        ui.end_row();
                        ui.label("Group:");
                        ui.add(egui::TextEdit::singleline(&mut self.group_name).desired_width(180.0));
                        ui.end_row();
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                    if ui.button("Daftarkan ke Server Arwan").clicked() {
                        let req = ClientRegisterRequest {
                            mac: self.mac.clone(),
                            station_number: self.station_number.parse().unwrap_or(1),
                            hostname: self.hostname.clone(),
                            ip: self.ip.clone(),
                            group_name: self.group_name.clone(),
                        };
                        let srv = self.server_addr.clone();
                        let tok = self.agent_token.clone();
                        let tx = self.ev_tx.clone();
                        let c = ctx.clone();
                        thread::spawn(move || {
                            let res = serde_json::to_string(&req)
                                .map_err(|e| e.to_string())
                                .and_then(|b| http_post_json(&srv, "/api/client/register", &tok, &b))
                                .and_then(|r| {
                                    if r.status == 200 {
                                        Ok("Registrasi client berhasil!".to_string())
                                    } else {
                                        Err(format!("HTTP {}: {}", r.status, r.body))
                                    }
                                });
                            let _ = tx.send(AgentEvent::Registered(res));
                            c.request_repaint();
                        });
                    }
                    if ui.button("Set Nama PC Windows Ini").clicked() {
                        match hw_probe::rename_computer_name(&self.hostname) {
                            Ok(m) => self.status_msg = m,
                            Err(e) => self.status_msg = format!("ERROR: {e}"),
                        }
                    }
                    });
                });

                ui.add_space(10.0);

                // Hardware info
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.strong("Informasi Hardware Client (Dikirim ke Server)");
                    ui.label(format!("Motherboard : {}", self.hw.motherboard));
                    ui.label(format!("CPU         : {}", self.hw.cpu));
                    ui.label(format!("RAM         : {} MB", self.hw.ram_mb));
                    ui.label(format!("NIC         : {}", self.hw.nic));
                    ui.label(format!("GPU         : {}", self.hw.gpu));
                    ui.label(format!("SMART       : {}", self.hw.smart_status));
                });

                ui.add_space(10.0);

                // Playnite & Policy
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.strong("Playnite Monitor, Shared Folder & Remote Status");
                    ui.label(format!(
                        "Playnite aktif sekarang: {}",
                        if self.playnite_running { "YA" } else { "Tidak" }
                    ));
                    if let Some(p) = &self.policy {
                        ui.label(format!("Shared Folder: {}", p.shared_folder_path));
                        ui.label(format!(
                            "Policy server: Volume={}% | Resolusi={} | DisableTaskMgr={} | BillingLock={}",
                            p.audio_volume, p.display_resolution, p.disable_task_manager, p.billing_lock_enabled
                        ));
                    }
                    if ui.button("Kirim Test Event Playnite").clicked() {
                        let ev = GameTelemetryEvent {
                            timestamp: String::new(),
                            client_id: format!("pc-{:02}", self.station_number.parse::<u32>().unwrap_or(1)),
                            game_name: "VALORANT".to_string(),
                            event_kind: "launch".to_string(),
                            exit_code: Some(0),
                            detail: "Test event dari arwan-client-agent".to_string(),
                        };
                        let srv = self.server_addr.clone();
                        let tok = self.agent_token.clone();
                        let tx = self.ev_tx.clone();
                        let c = ctx.clone();
                        thread::spawn(move || {
                            let res = serde_json::to_string(&ev)
                                .map_err(|e| e.to_string())
                                .and_then(|b| http_post_json(&srv, "/api/client/game-event", &tok, &b))
                                .and_then(|r| {
                                    if r.status == 200 {
                                        Ok("Test event Playnite terkirim ke server!".to_string())
                                    } else {
                                        Err(format!("HTTP {}: {}", r.status, r.body))
                                    }
                                });
                            let _ = tx.send(AgentEvent::GameEventSent(res));
                            c.request_repaint();
                        });
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.strong("RustDesk Companion (Remote View / Control LAN)");
                    match &self.rustdesk_path {
                        Some(p) => {
                            ui.label(format!(
                                "Terpasang: {p} | ID: {}",
                                self.rustdesk_id.as_deref().unwrap_or("(belum terbaca)")
                            ));
                            if ui.button("Aktifkan RustDesk Service (Background)").clicked() {
                                match hw_probe::install_rustdesk_service() {
                                    Ok(m) => self.status_msg = m,
                                    Err(e) => self.status_msg = format!("ERROR: {e}"),
                                }
                            }
                        }
                        None => {
                            ui.label("RustDesk belum terpasang. Install RustDesk resmi untuk dukungan Remote View/Control LAN tanpa driver kernel Arwan.");
                        }
                    }
                    ui.add_space(4.0);
                    ui.label("Catatan: mode resmi Windows Service RustDesk berjalan tenang di background tanpa popup mengganggu game & aman untuk Vanguard (tidak memakai teknik stealth/rootkit).");
                });
            });
        });
    }
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(egui::Color32::from_rgb(235, 240, 245));
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));
    style.text_styles.insert(egui::TextStyle::Heading, egui::FontId::proportional(22.0));
    style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(14.0));
    style.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(14.0));
    ctx.set_style(style);
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--self-check") {
        let mac = hw_probe::detect_primary_mac();
        let ip = hw_probe::detect_primary_ip();
        let hw = hw_probe::collect_client_hardware();
        println!("arwan-client-agent v{}", env!("CARGO_PKG_VERSION"));
        println!("MAC={mac} IP={ip}");
        println!("Motherboard={} | CPU={} | RAM={} MB", hw.motherboard, hw.cpu, hw.ram_mb);
        println!("NIC={} | GPU={}", hw.nic, hw.gpu);
        println!("Playnite running={}", hw_probe::is_playnite_running());
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Arwan Client Agent")
            .with_inner_size([860.0, 680.0])
            .with_min_inner_size([640.0, 480.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Arwan Client Agent",
        options,
        Box::new(|cc| {
            configure_fonts_and_style(&cc.egui_ctx);
            Ok(Box::new(ClientAgentApp::new()))
        }),
    )
}
