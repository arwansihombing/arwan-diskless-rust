//! Arwan Master Image Tool (Tahap 6 â€” DISM mount/inject/validate + WinPE iSCSI startup).
//!
//! Run without arguments for the desktop egui UI, or with `--self-check` for CLI verification.

mod capture;
mod dism;
mod readiness;
mod tweaker;
mod uploader;

use arwan_shared::{
    nic_manifest::{NicBundleMode, NicInjectionPlan},
    AGENT_TOKEN_FILE, APP_NAME, BUILD_STAGE, DEFAULT_ISCSI_IQN_BASE, DEFAULT_ISCSI_PORT,
    DRIVER_REPO_DIR, HTTP_ROOT_DIR, IMAGES_DIR,
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(PartialEq, Eq)]
enum ToolTab {
    Readiness,
    Tweaker,
    WinPeIscsi,
    DriverInject,
    CapturePublish,
    LanUpload,
}

struct ImageToolApp {
    tab: ToolTab,
    tweak_opts: tweaker::TweakOptions,
    // WinPE / Mount fields
    wim_path: String,
    wim_index: String,
    mount_dir: String,
    server_ip: String,
    iscsi_port: String,
    target_iqn: String,
    // Driver inject fields
    driver_dir: String,
    driver_role: String,
    nic_manifest_path: String,
    nic_bundle_mode: NicBundleMode,
    nic_pci_ids_input: String,
    nic_last_plan: Option<NicInjectionPlan>,
    // Capture & publish fields
    capture_source_dir: String,
    capture_out_wim: String,
    capture_name: String,
    publish_src_file: String,
    publish_dest_dir: String,
    // LAN Upload fields (Client Windows 11 SSD -> Server Master Image SSD)
    upload_server: String,
    upload_token: String,
    upload_image_id: String,
    upload_image_name: String,
    upload_file_path: String,
    upload_use_compression: bool,
    // Background task output
    busy: bool,
    output_log: String,
    result_rx: Receiver<Result<String, String>>,
    result_tx: Sender<Result<String, String>>,
}

impl ImageToolApp {
    fn new() -> Self {
        let (result_tx, result_rx) = mpsc::channel();
        let dism_ok = dism::check_dism_available();
        let initial_log = if dism_ok {
            format!("Siap. DISM ditemukan di {}.", dism::DISM_EXE)
        } else {
            format!("PERINGATAN: DISM tidak ditemukan di {}.", dism::DISM_EXE)
        };

        Self {
            tab: ToolTab::Readiness,
            tweak_opts: tweaker::TweakOptions::default(),
            wim_path: r"C:\ArwanBuild\winpe\boot.wim".to_string(),
            wim_index: "1".to_string(),
            mount_dir: r"C:\ArwanBuild\mount".to_string(),
            server_ip: "192.168.8.17".to_string(),
            iscsi_port: DEFAULT_ISCSI_PORT.to_string(),
            target_iqn: format!("{}:target-main", DEFAULT_ISCSI_IQN_BASE),
            driver_dir: format!(r"{}\nic", DRIVER_REPO_DIR),
            driver_role: "NIC (Boot-Critical)".to_string(),
            nic_manifest_path: resolve_default_manifest_path(),
            nic_bundle_mode: NicBundleMode::Minimal,
            nic_pci_ids_input: "PCI\\VEN_10EC&DEV_8168\nPCI\\VEN_8086&DEV_15B8".to_string(),
            nic_last_plan: None,
            capture_source_dir: r"D:\".to_string(),
            capture_out_wim: r"C:\ArwanBuild\master-win11.wim".to_string(),
            capture_name: "Arwan-Win11-Master".to_string(),
            publish_src_file: r"C:\ArwanBuild\winpe\boot.wim".to_string(),
            publish_dest_dir: format!(r"{}\wim", HTTP_ROOT_DIR),
            upload_server: "192.168.8.17:8080".to_string(),
            upload_token: std::fs::read_to_string(AGENT_TOKEN_FILE)
                .map(|s| s.trim().to_string())
                .unwrap_or_default(),
            upload_image_id: "win11-master".to_string(),
            upload_image_name: "Windows 11 Master Image".to_string(),
            upload_file_path: r"C:\ArwanBuild\master-win11.wim".to_string(),
            upload_use_compression: true,
            busy: false,
            output_log: initial_log,
            result_rx,
            result_tx,
        }
    }

    fn run_bg<F>(&mut self, ctx: &egui::Context, label: &str, f: F)
    where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        if self.busy {
            return;
        }
        self.busy = true;
        self.output_log = format!("Menjalankan: {}...\n(Mohon tunggu, DISM berjalan di background)", label);
        let tx = self.result_tx.clone();
        let repaint_ctx = ctx.clone();
        thread::spawn(move || {
            let res = f();
            let _ = tx.send(res);
            repaint_ctx.request_repaint();
        });
    }

    fn drain_results(&mut self) {
        while let Ok(res) = self.result_rx.try_recv() {
            self.busy = false;
            match res {
                Ok(out) => self.output_log = out,
                Err(err) => self.output_log = format!("ERROR:\n{}", err),
            }
        }
    }
}

impl eframe::App for ImageToolApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_results();

        egui::TopBottomPanel::top("imgtool_header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(format!("{} â€” Image Tool", APP_NAME));
                ui.add_space(16.0);
                if self.busy {
                    ui.colored_label(egui::Color32::from_rgb(255, 205, 86), "â— MEMPROSES...");
                } else {
                    ui.colored_label(egui::Color32::from_rgb(76, 217, 100), "â— SIAP");
                }
            });
            ui.label(format!("Tahap: {}", BUILD_STAGE));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, ToolTab::Readiness, "0. Cek Siap Upload");
                ui.selectable_value(&mut self.tab, ToolTab::Tweaker, "0b. Tweaker Gaming");
                ui.selectable_value(&mut self.tab, ToolTab::WinPeIscsi, "1. WinPE & iSCSI Startup");
                ui.selectable_value(&mut self.tab, ToolTab::DriverInject, "2. Driver Injection (NIC / GPU)");
                ui.selectable_value(&mut self.tab, ToolTab::CapturePublish, "3. Capture & Publish");
                ui.selectable_value(&mut self.tab, ToolTab::LanUpload, "4. Upload ke Server (LAN)");
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            match self.tab {
                ToolTab::Readiness => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Persiapan & Audit Dependensi Windows 11 Client (Sebelum Capture & Upload)");
                        ui.add_space(6.0);
                        ui.label("Pastikan semua dependensi sudah siap di dalam image agar boot pertama mulus tanpa crash (tanpa bypass Secure Boot/TPM/HVCI):");
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Audit Kesiapan PC Ini").clicked() {
                                self.run_bg(ctx, "Audit kesiapan Windows 11", readiness::check_client_readiness);
                            }
                            if ui.button("Set MSiSCSI = Automatic").clicked() {
                                self.run_bg(ctx, "Aktifkan MSiSCSI Automatic", readiness::enable_msiscsi_automatic);
                            }
                            if ui.button("Matikan Hibernate (Hapus hiberfil.sys)").clicked() {
                                self.run_bg(ctx, "powercfg /h off", readiness::disable_hibernation);
                            }
                            if ui.button("Salin Agent ke C:\\ArwanClient").clicked() {
                                self.run_bg(ctx, "Bundle arwan-client-agent.exe", readiness::bundle_client_agent_into_os);
                            }
                            if ui.button("Install & Aktifkan RustDesk Service").clicked() {
                                self.run_bg(ctx, "Install & aktifkan RustDesk Service", readiness::install_and_enable_rustdesk_service);
                            }
                            if ui.button("Auto-Start Agent (Task ONLOGON)").clicked() {
                                self.run_bg(ctx, "Buat Scheduled Task ArwanClientAgent", readiness::setup_agent_autostart_task);
                            }
                            if ui.button("Panduan Sysprep (SID Hygiene)").clicked() {
                                self.run_bg(ctx, "Info Sysprep", readiness::sysprep_info_text);
                            }
                        });
                    });
                }
                ToolTab::Tweaker => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Tweaker Gaming Client (Menekan RAM & Jumlah Proses â€” Aman untuk Game & Vanguard)");
                        ui.add_space(4.0);
                        ui.label("Berlaku untuk Windows 10/11 client sebelum capture & upload. TIDAK menyentuh HVCI, TPM, Secure Boot, Vanguard, Store, DirectX, maupun Audio/LAN.");
                        ui.add_space(6.0);
                        ui.checkbox(&mut self.tweak_opts.disable_telemetry, "Matikan Telemetry & DiagTrack (hemat RAM & trafik background)");
                        ui.checkbox(&mut self.tweak_opts.disable_sysmain_wsearch, "Matikan SysMain (Superfetch) & Windows Search Indexing (sangat penting untuk diskless!)");
                        ui.checkbox(&mut self.tweak_opts.disable_spooler_maps, "Matikan Print Spooler & MapsBroker");
                        ui.checkbox(&mut self.tweak_opts.disable_bg_apps_and_ads, "Matikan Background UWP Apps, Widgets/News, & Consumer Suggestions");
                        ui.checkbox(&mut self.tweak_opts.disable_gamedvr_recording, "Matikan GameDVR / Background Recording (hemat RAM/VRAM & write-back)");
                        ui.checkbox(&mut self.tweak_opts.high_performance_power, "Power Plan: High Performance (cegah CPU throttling saat game)");
                        ui.checkbox(&mut self.tweak_opts.remove_safe_bloat_appx, "Hapus bloatware bawaan aman (Bing News/Weather, Clipchamp, Solitaire, People, Feedback Hub)");
                        ui.checkbox(&mut self.tweak_opts.disable_xbox_services, "[Opsional] Matikan Xbox Services (jangan centang jika memakai Game Pass / login Xbox)");
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Audit RAM, Proses & Service").clicked() {
                                self.run_bg(ctx, "Audit tweak client", tweaker::audit_tweaks);
                            }
                            if ui.button("Terapkan Tweak Terpilih").clicked() {
                                let opts = self.tweak_opts.clone();
                                self.run_bg(ctx, "Terapkan gaming client tweaks", move || tweaker::apply_tweaks(&opts));
                            }
                            if ui.button("Pulihkan Service Default").clicked() {
                                self.run_bg(ctx, "Pulihkan service default", tweaker::restore_safe_defaults);
                            }
                        });
                    });
                }
                ToolTab::WinPeIscsi => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Mount & Injeksi Konfigurasi iSCSI ke boot.wim (WinPE)");
                        ui.add_space(6.0);
                        egui::Grid::new("winpe_grid")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("File WIM/ESD:");
                                ui.add(egui::TextEdit::singleline(&mut self.wim_path).desired_width(520.0));
                                ui.end_row();
                                ui.label("Image Index:");
                                ui.add(egui::TextEdit::singleline(&mut self.wim_index).desired_width(120.0));
                                ui.end_row();
                                ui.label("Folder Mount:");
                                ui.add(egui::TextEdit::singleline(&mut self.mount_dir).desired_width(520.0));
                                ui.end_row();
                                ui.label("Server IP (iSCSI):");
                                ui.add(egui::TextEdit::singleline(&mut self.server_ip).desired_width(240.0));
                                ui.end_row();
                                ui.label("Port iSCSI:");
                                ui.add(egui::TextEdit::singleline(&mut self.iscsi_port).desired_width(120.0));
                                ui.end_row();
                                ui.label("Target IQN:");
                                ui.add(egui::TextEdit::singleline(&mut self.target_iqn).desired_width(520.0));
                                ui.end_row();
                            });

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Info WIM").clicked() {
                                let w = self.wim_path.clone();
                                self.run_bg(ctx, "DISM /Get-ImageInfo", move || dism::get_image_info(&w));
                            }
                            if ui.button("Mount Image").clicked() {
                                let w = self.wim_path.clone();
                                let m = self.mount_dir.clone();
                                let idx = self.wim_index.parse::<u32>().unwrap_or(1);
                                self.run_bg(ctx, "DISM /Mount-Image", move || dism::mount_image(&w, idx, &m));
                            }
                            if ui.button("Inject iSCSI Startup").clicked() {
                                let m = self.mount_dir.clone();
                                let ip = self.server_ip.clone();
                                let port = self.iscsi_port.parse::<u16>().unwrap_or(DEFAULT_ISCSI_PORT);
                                let iqn = self.target_iqn.clone();
                                self.run_bg(ctx, "Inject startnet.cmd & unattend.xml", move || {
                                    dism::inject_winpe_iscsi_startup(&m, &ip, port, &iqn)
                                });
                            }
                            if ui.button("Validasi Image").clicked() {
                                let m = self.mount_dir.clone();
                                self.run_bg(ctx, "Validasi WinPE iSCSI", move || dism::validate_mounted_image(&m));
                            }
                            if ui.button("Commit & Unmount").clicked() {
                                let m = self.mount_dir.clone();
                                self.run_bg(ctx, "DISM /Unmount-Image /Commit", move || dism::unmount_image(&m, true));
                            }
                            if ui.button("Discard & Unmount").clicked() {
                                let m = self.mount_dir.clone();
                                self.run_bg(ctx, "DISM /Unmount-Image /Discard", move || dism::unmount_image(&m, false));
                            }
                        });
                    });
                }
                ToolTab::DriverInject => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Injeksi Driver Lokal ke Offline Image via DISM (/Add-Driver /Recurse)");
                        ui.add_space(6.0);
                        ui.label("Aturan: NIC = BOOT-CRITICAL (wajib di boot.wim & image); GPU = NON-BOOT-CRITICAL (sesuai profile client).");
                        ui.add_space(6.0);
                        egui::Grid::new("drv_grid")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Folder Mount:");
                                ui.add(egui::TextEdit::singleline(&mut self.mount_dir).desired_width(520.0));
                                ui.end_row();
                                ui.label("Folder Driver Lokal:");
                                ui.add(egui::TextEdit::singleline(&mut self.driver_dir).desired_width(520.0));
                                ui.end_row();
                                ui.label("Kategori Driver:");
                                ui.horizontal(|ui| {
                                    ui.selectable_value(&mut self.driver_role, "NIC (Boot-Critical)".to_string(), "NIC (Boot-Critical)");
                                    ui.selectable_value(&mut self.driver_role, "GPU (Non-Boot-Critical)".to_string(), "GPU (Non-Boot-Critical)");
                                });
                                ui.end_row();
                            });

                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Inject Driver (/Recurse)").clicked() {
                                let m = self.mount_dir.clone();
                                let d = self.driver_dir.clone();
                                self.run_bg(ctx, "DISM /Add-Driver /Recurse", move || {
                                    dism::add_driver_recursive(&m, &d)
                                });
                            }
                            if ui.button("Daftar Driver Terpasang").clicked() {
                                let m = self.mount_dir.clone();
                                self.run_bg(ctx, "DISM /Get-Drivers", move || dism::get_installed_drivers(&m));
                            }
                            if ui.button("Deteksi PCI HWID Lokal").clicked() {
                                self.run_bg(ctx, "Get-PnpDevice Net/Display", move || {
                                    let out = std::process::Command::new("powershell")
                                        .args([
                                            "-NoProfile",
                                            "-NonInteractive",
                                            "-Command",
                                            "Get-PnpDevice -Class Net,Display -PresentOnly | Select-Object Class,Status,FriendlyName,InstanceId | Format-Table -AutoSize | Out-String",
                                        ])
                                        .output()
                                        .map_err(|e| format!("Gagal deteksi PCI HWID: {}", e))?;
                                    Ok(String::from_utf8_lossy(&out.stdout).to_string())
                                });
                            }
                        });
                    });

                    ui.add_space(10.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Inject NIC Drivers into WinPE (Tiered Manifest Dry-Run)");
                        ui.add_space(4.0);
                        ui.label("Auto-matches target client PCI IDs against drivers/nic/manifest.json. Fails safe if any PCI ID is missing. Development mode executes DISM dry-run only.");
                        ui.add_space(6.0);

                        egui::Grid::new("nic_manifest_grid")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Manifest JSON:");
                                ui.add(egui::TextEdit::singleline(&mut self.nic_manifest_path).desired_width(520.0));
                                ui.end_row();
                                ui.label("Bundle Mode:");
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut self.nic_bundle_mode,
                                        NicBundleMode::Minimal,
                                        "Minimal (Tier 1 + matching Tier 2 â€” Default)",
                                    );
                                    ui.selectable_value(
                                        &mut self.nic_bundle_mode,
                                        NicBundleMode::Full,
                                        "Full (Tier 1-3)",
                                    );
                                });
                                ui.end_row();
                                ui.label("Client PCI IDs:");
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.nic_pci_ids_input)
                                        .desired_rows(3)
                                        .desired_width(520.0),
                                );
                                ui.end_row();
                            });

                        ui.add_space(6.0);
                        if ui.button("Inject NIC Drivers into WinPE").clicked() {
                            let pci_ids: Vec<String> = self
                                .nic_pci_ids_input
                                .split(|c: char| c == ',' || c == '\n' || c == '\r' || c == ';')
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect();
                            let manifest_path = Path::new(self.nic_manifest_path.trim());
                            match dism::dry_run_nic_winpe_plan(
                                manifest_path,
                                &self.mount_dir,
                                self.nic_bundle_mode,
                                &pci_ids,
                            ) {
                                Ok((plan, report)) => {
                                    self.nic_last_plan = Some(plan);
                                    self.output_log = report;
                                }
                                Err(e) => {
                                    self.nic_last_plan = None;
                                    self.output_log = format!("ERROR:\n{}", e);
                                }
                            }
                        }

                        if let Some(plan) = &self.nic_last_plan {
                            ui.add_space(6.0);
                            ui.label(format!(
                                "Estimated bundle size: {:.1} MB ({} driver package(s))",
                                plan.estimated_size_mb,
                                plan.selected_drivers.len()
                            ));
                            if !plan.can_proceed_boot {
                                ui.colored_label(
                                    egui::Color32::from_rgb(255, 110, 90),
                                    "FAIL-SAFE BLOCKED: One or more client PCI IDs are missing from manifest.json. See docs/nic-driver-management.md before booting.",
                                );
                            } else {
                                ui.colored_label(
                                    egui::Color32::from_rgb(76, 217, 100),
                                    "READY: All requested PCI IDs matched in manifest.json (dry-run verified).",
                                );
                            }
                            for item in &plan.per_pci_results {
                                let col = if item.status == "injected" {
                                    egui::Color32::from_rgb(76, 217, 100)
                                } else {
                                    egui::Color32::from_rgb(255, 110, 90)
                                };
                                ui.colored_label(
                                    col,
                                    format!("[{}] {} â€” {}", item.status.to_ascii_uppercase(), item.pci_id, item.message),
                                );
                            }
                        }
                    });
                }
                ToolTab::CapturePublish => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Capture Image & Publish ke Server");
                        ui.add_space(6.0);
                        egui::Grid::new("cap_grid")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Sumber Capture:");
                                ui.add(egui::TextEdit::singleline(&mut self.capture_source_dir).desired_width(520.0));
                                ui.end_row();
                                ui.label("Output WIM:");
                                ui.add(egui::TextEdit::singleline(&mut self.capture_out_wim).desired_width(520.0));
                                ui.end_row();
                                ui.label("Nama Image:");
                                ui.add(egui::TextEdit::singleline(&mut self.capture_name).desired_width(300.0));
                                ui.end_row();
                            });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Capture Image (DISM)").clicked() {
                                let s = self.capture_source_dir.clone();
                                let o = self.capture_out_wim.clone();
                                let n = self.capture_name.clone();
                                self.run_bg(ctx, "DISM /Capture-Image", move || dism::capture_image(&s, &o, &n));
                            }
                        });

                        ui.add_space(12.0);
                        ui.separator();
                        ui.add_space(8.0);
                        ui.strong("Publish ke Server (HTTP boot.wim / Master Image SSD)");
                        ui.add_space(6.0);
                        egui::Grid::new("pub_grid")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("File Sumber:");
                                ui.add(egui::TextEdit::singleline(&mut self.publish_src_file).desired_width(520.0));
                                ui.end_row();
                                ui.label("Folder Tujuan Server:");
                                ui.add(egui::TextEdit::singleline(&mut self.publish_dest_dir).desired_width(520.0));
                                ui.end_row();
                            });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Publish Sekarang").clicked() {
                                let s = self.publish_src_file.clone();
                                let d = self.publish_dest_dir.clone();
                                self.run_bg(ctx, "Publish ke server", move || dism::publish_file(&s, &d));
                            }
                            if ui.button("Set Tujuan: httpboot\\wim").clicked() {
                                self.publish_dest_dir = format!(r"{}\wim", HTTP_ROOT_DIR);
                            }
                            if ui.button("Set Tujuan: Master Image Dir").clicked() {
                                self.publish_dest_dir = IMAGES_DIR.to_string();
                            }
                        });
                    });
                }
                ToolTab::LanUpload => {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.strong("Upload Master Image Windows 11 dari PC Client ke Server Arwan (HTTP Chunked Streaming)");
                        ui.add_space(6.0);
                        ui.label("Langkah: Capture SSD Windows 11 (Tab 3 / DISM) ke .wim/.vhdx/.raw, lalu upload ke server di bawah ini.");
                        ui.add_space(6.0);
                        egui::Grid::new("upl_grid")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Server (IP:Port):");
                                ui.add(egui::TextEdit::singleline(&mut self.upload_server).desired_width(260.0));
                                ui.end_row();
                                ui.label("Agent Token:");
                                ui.add(egui::TextEdit::singleline(&mut self.upload_token).desired_width(420.0).password(true));
                                ui.end_row();
                                ui.label("Image ID:");
                                ui.add(egui::TextEdit::singleline(&mut self.upload_image_id).desired_width(260.0));
                                ui.end_row();
                                ui.label("Nama Image:");
                                ui.add(egui::TextEdit::singleline(&mut self.upload_image_name).desired_width(420.0));
                                ui.end_row();
                                ui.label("File Image Lokal:");
                                ui.add(egui::TextEdit::singleline(&mut self.upload_file_path).desired_width(520.0));
                                ui.end_row();
                            });
                        ui.add_space(6.0);
                        ui.checkbox(
                            &mut self.upload_use_compression,
                            "Kompresi adaptif gzip saat transfer (AMAN: otomatis cek raw_len, fallback raw bila gagal, file tersimpan 100% utuh di server)",
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if self.busy { ui.disable(); }
                            if ui.button("Upload ke Server Arwan Sekarang").clicked() {
                                let srv = self.upload_server.clone();
                                let tok = self.upload_token.clone();
                                let id = self.upload_image_id.clone();
                                let name = self.upload_image_name.clone();
                                let fp = self.upload_file_path.clone();
                                let use_comp = self.upload_use_compression;
                                self.run_bg(ctx, "Streaming HTTP Upload ke server", move || {
                                    uploader::upload_image_to_server(&srv, &tok, &id, &name, &fp, use_comp, |_done, _tot, _sp| {})
                                });
                            }
                        });
                    });
                }
            }

            ui.add_space(12.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.strong("Output DISM & Log Validasi");
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.monospace(&self.output_log);
                    });
            });
        });
    }
}

fn resolve_default_manifest_path() -> String {
    let candidates = [
        PathBuf::from(r"drivers\nic\manifest.json"),
        PathBuf::from(r"C:\ArwanBuild\output\drivers\nic\manifest.json"),
        PathBuf::from(DRIVER_REPO_DIR).join("nic").join("manifest.json"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("drivers").join("nic").join("manifest.json");
            if p.is_file() {
                return p.display().to_string();
            }
            if let Some(parent) = dir.parent() {
                let p2 = parent.join("drivers").join("nic").join("manifest.json");
                if p2.is_file() {
                    return p2.display().to_string();
                }
            }
        }
    }
    for c in candidates {
        if c.is_file() {
            return c.display().to_string();
        }
    }
    r"drivers\nic\manifest.json".to_string()
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = Some(egui::Color32::from_rgb(235, 240, 245));
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(22.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, egui::FontId::monospace(14.0));
    ctx.set_style(style);
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--self-check") {
        println!("arwan-image-tool v{} â€” {}", env!("CARGO_PKG_VERSION"), BUILD_STAGE);
        println!("DISM ({}) tersedia: {}", dism::DISM_EXE, dism::check_dism_available());
        println!("\n--- Preview startnet.cmd ---");
        println!(
            "{}",
            dism::generate_startnet_cmd(
                "192.168.8.17",
                DEFAULT_ISCSI_PORT,
                &format!("{}:target-main", DEFAULT_ISCSI_IQN_BASE)
            )
        );
        return Ok(());
    }

    if args.get(1).map(|s| s.as_str()) == Some("--check-client-ready") {
        match readiness::check_client_readiness() {
            Ok(rep) => {
                println!("{rep}");
                return Ok(());
            }
            Err(e) => {
                eprintln!("ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if args.get(1).map(|s| s.as_str()) == Some("--audit-tweaks") {
        match tweaker::audit_tweaks() {
            Ok(rep) => {
                println!("{rep}");
                return Ok(());
            }
            Err(e) => {
                eprintln!("ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    if args.get(1).map(|s| s.as_str()) == Some("capture") {
        match capture::run_capture_cli(&args[2..]) {
            Ok(msg) => {
                println!("{msg}");
                return Ok(());
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }

    if args.get(1).map(|s| s.as_str()) == Some("--upload") {
        // Usage: arwan-image-tool.exe --upload <file> <server:port> <token> <image_id> <name>
        if args.len() < 7 {
            eprintln!("Usage: arwan-image-tool.exe --upload <file> <server:port> <token> <image_id> <name>");
            std::process::exit(1);
        }
        let res = uploader::upload_image_to_server(
            &args[3],
            &args[4],
            &args[5],
            &args[6],
            &args[2],
            true,
            |done, total, speed| {
                let pct = if total > 0 { (done as f64 / total as f64) * 100.0 } else { 100.0 };
                println!("Progress: {done}/{total} bytes ({pct:.1}%) @ {speed:.2} MB/s");
            },
        );
        match res {
            Ok(msg) => {
                println!("{msg}");
                return Ok(());
            }
            Err(e) => {
                eprintln!("ERROR: {e}");
                std::process::exit(1);
            }
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Arwan Image Tool")
            .with_inner_size([1040.0, 700.0])
            .with_min_inner_size([760.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Arwan Image Tool",
        options,
        Box::new(|cc| {
            configure_fonts_and_style(&cc.egui_ctx);
            Ok(Box::new(ImageToolApp::new()))
        }),
    )
}
