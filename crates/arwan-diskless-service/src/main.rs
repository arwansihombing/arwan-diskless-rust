//! Arwan Diskless Service (Tahap 3 — Windows Service, IPC, DHCP & TFTP).
//!
//! Subcommands:
//!   (none) / service  Start under Windows Service Control Manager (SCM)
//!   --console         Run interactively in terminal (Ctrl+C to stop)
//!   install           Register `ArwanDisklessService` as AutoStart Windows Service
//!   uninstall         Stop and remove `ArwanDisklessService`
//!   status            Query SCM status and verify named pipe IPC connection

mod clients;
mod config;
mod controller;
mod dhcp;
mod drivers;
mod health;
mod http;
mod ipc;
mod iscsi;
mod logger;
mod net_detect;
mod service_mgr;
mod tftp;
mod writeback;

use arwan_shared::{
    default_components, ComponentKind, ServiceStatus, APP_NAME, BUILD_STAGE, CONFIG_FILE, LOG_FILE,
    SERVICE_NAME,
};
use chrono::Local;
use clients::RegistryStore;
use controller::ComponentController;
use dhcp::DhcpMetrics;
use http::HttpMetrics;
use ipc::SharedState;
use iscsi::IscsiMetrics;
use writeback::{SuperModeLock, WritebackMetrics};
use std::ffi::OsString;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tftp::TftpMetrics;
use tokio::sync::{watch, RwLock};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
    ServiceStatus as WinServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(ffi_service_main, windows_service_main);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("service");

    let result = match cmd {
        "install" => service_mgr::install_service(),
        "uninstall" => service_mgr::uninstall_service(),
        "status" => service_mgr::print_status(),
        "--console" | "console" => run_console_mode(),
        "service" => run_as_windows_service(),
        "--help" | "-h" | "help" => {
            print_usage();
            Ok(())
        }
        other => {
            eprintln!("Argumen tidak dikenal: {}", other);
            print_usage();
            std::process::exit(1);
        }
    };

    if let Err(err) = result {
        eprintln!("ERROR: {}", err);
        std::process::exit(1);
    }
}

fn print_usage() {
    println!("{} — {}", APP_NAME, SERVICE_NAME);
    println!("Penggunaan:");
    println!("  arwan-diskless-service.exe install     Daftarkan sebagai Windows Service (AutoStart)");
    println!("  arwan-diskless-service.exe uninstall   Hentikan dan hapus Windows Service");
    println!("  arwan-diskless-service.exe status      Cek status SCM & uji koneksi IPC named pipe");
    println!("  arwan-diskless-service.exe --console   Jalankan interaktif di terminal (dev/debug)");
    println!("  arwan-diskless-service.exe service     Entry point Windows Service Control Manager");
}

fn run_as_windows_service() -> Result<(), String> {
    match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        Ok(()) => Ok(()),
        Err(windows_service::Error::Winapi(io_err)) if io_err.raw_os_error() == Some(1063) => {
            println!("service starting");
            println!(
                "{} ({}) v{} — {}",
                APP_NAME,
                SERVICE_NAME,
                env!("CARGO_PKG_VERSION"),
                BUILD_STAGE
            );
            println!();
            println!(
                "Catatan: binary ini dijalankan di luar Windows Service Control Manager (error 1063)."
            );
            println!("Gunakan salah satu opsi berikut:");
            println!("  arwan-diskless-service.exe install     (atau jalankan install-service.ps1)");
            println!("  arwan-diskless-service.exe --console   (untuk uji interaktif di terminal)");
            println!("  arwan-diskless-service.exe status      (untuk cek status & IPC)");
            Ok(())
        }
        Err(e) => Err(format!("Gagal memulai service dispatcher: {}", e)),
    }
}

fn windows_service_main(_arguments: Vec<OsString>) {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let event_handler = move |control_event| -> ServiceControlHandlerResult {
        match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                logger::info("SCM mengirim perintah Stop/Shutdown.", false);
                let _ = shutdown_tx.send(true);
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle = match service_control_handler::register(SERVICE_NAME, event_handler) {
        Ok(h) => h,
        Err(e) => {
            logger::error(&format!("Gagal mendaftarkan control handler: {}", e), false);
            return;
        }
    };

    let _ = status_handle.set_service_status(WinServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::StartPending,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 1,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    });

    let _ = status_handle.set_service_status(WinServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });

    let run_result = run_service_runtime(shutdown_rx, false);

    let exit_code = match run_result {
        Ok(()) => ServiceExitCode::Win32(0),
        Err(e) => {
            logger::error(&format!("Runtime service berhenti dengan error: {}", e), false);
            ServiceExitCode::ServiceSpecific(1)
        }
    };

    let _ = status_handle.set_service_status(WinServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code,
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    });
}

fn run_console_mode() -> Result<(), String> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Gagal membuat Tokio runtime: {}", e))?;

    rt.block_on(async move {
        let tx = shutdown_tx.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            logger::info("Ctrl+C diterima, menghentikan mode konsol...", true);
            let _ = tx.send(true);
        });

        run_service_core(shutdown_rx, true).await
    })
}

fn run_service_runtime(shutdown_rx: watch::Receiver<bool>, echo_stdout: bool) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Gagal membuat Tokio runtime: {}", e))?;

    rt.block_on(run_service_core(shutdown_rx, echo_stdout))
}

async fn run_service_core(
    mut shutdown_rx: watch::Receiver<bool>,
    echo_stdout: bool,
) -> Result<(), String> {
    logger::ensure_data_dir()?;
    let auth_token = ipc::init_auth_token()?;
    let agent_token = http::init_agent_token()?;
    let started_at = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    // Detect LAN NICs
    let nics = net_detect::detect_nics();
    if nics.is_empty() {
        logger::warn("Tidak ada NIC IPv4 aktif yang terdeteksi.", echo_stdout);
    } else {
        let summary = nics
            .iter()
            .map(|n| format!("{}={}/{}", n.name, n.ip, n.prefix_len))
            .collect::<Vec<_>>()
            .join(", ");
        logger::info(&format!("NIC IPv4 terdeteksi: {}", summary), echo_stdout);
    }

    let initial_nic = net_detect::select_nic(&nics, None, None);
    let cfg = Arc::new(config::load_or_create_config(initial_nic)?);
    let preferred_ip = cfg.bind_ip.as_deref().and_then(|s| s.parse::<Ipv4Addr>().ok());
    let pool_hint = cfg.dhcp_pool_start.parse::<Ipv4Addr>().ok();
    let _ = drivers::ensure_driver_repo(&cfg.driver_repo_dir);
    let selected_nic = net_detect::select_nic(&nics, preferred_ip, pool_hint);
    let server_ip = selected_nic
        .map(|n| n.ip)
        .unwrap_or(Ipv4Addr::LOCALHOST);

    logger::info(
        &format!(
            "service starting - {} ({}) v{} | {} | PID={} | Config={} | ServerIP={}",
            APP_NAME,
            SERVICE_NAME,
            env!("CARGO_PKG_VERSION"),
            BUILD_STAGE,
            std::process::id(),
            CONFIG_FILE,
            server_ip
        ),
        echo_stdout,
    );

    let dhcp_metrics = Arc::new(DhcpMetrics::default());
    let tftp_metrics = Arc::new(TftpMetrics::default());
    let http_metrics = Arc::new(HttpMetrics::default());
    let iscsi_metrics = Arc::new(IscsiMetrics::default());
    let wb_metrics = Arc::new(WritebackMetrics::default());
    let super_lock = Arc::new(SuperModeLock::default());
    let http_url_label = format!("http://{}:{}", server_ip, cfg.http_port);
    let iscsi_iqn_label = format!("{}:target-main", cfg.iscsi_iqn_base);
    let registry = Arc::new(RwLock::new(RegistryStore::load_or_init()));
    let clients_total = registry.read().await.clients.len();

    let status = Arc::new(RwLock::new(ServiceStatus {
        service_name: SERVICE_NAME.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        stage: BUILD_STAGE.to_string(),
        running: true,
        pid: std::process::id(),
        uptime_secs: 0,
        started_at,
        clients_online: 0,
        clients_total,
        log_file: LOG_FILE.to_string(),
        components: default_components(),
    }));

    let controller = Arc::new(ComponentController::new(
        Arc::clone(&status),
        Arc::clone(&registry),
        agent_token.clone(),
        Arc::clone(&cfg),
        nics.clone(),
        server_ip,
        Arc::clone(&dhcp_metrics),
        Arc::clone(&tftp_metrics),
        Arc::clone(&http_metrics),
        Arc::clone(&iscsi_metrics),
        Arc::clone(&wb_metrics),
        echo_stdout,
    ));

    let state = Arc::new(SharedState {
        status,
        controller: Arc::clone(&controller),
        registry,
        start_instant: Instant::now(),
        auth_token,
        echo_stdout,
        dhcp_metrics,
        tftp_metrics,
        http_metrics,
        iscsi_metrics,
        wb_metrics,
        super_lock,
        dhcp_mode_label: format!("{:?}", cfg.dhcp_mode),
        bind_ip_label: server_ip.to_string(),
        tftp_root_label: cfg.tftp_root.clone(),
        http_url_label,
        iscsi_iqn_label,
        agent_token,
        server_config: Arc::clone(&cfg),
    });

    // IPC named pipe server
    let ipc_state = Arc::clone(&state);
    let ipc_rx = shutdown_rx.clone();
    let ipc_task = tokio::spawn(async move {
        if let Err(e) = ipc::run_ipc_server(ipc_state, ipc_rx).await {
            logger::error(&format!("IPC server error: {}", e), echo_stdout);
        }
    });

    // Start enabled individual components
    for (kind, enabled) in [
        (ComponentKind::Dhcp, cfg.dhcp_enabled),
        (ComponentKind::Tftp, cfg.tftp_enabled),
        (ComponentKind::Http, cfg.http_enabled),
        (ComponentKind::Iscsi, cfg.iscsi_enabled),
    ] {
        if enabled {
            if let Err(e) = controller.start_component(kind).await {
                logger::error(&format!("Gagal start {:?}: {}", kind, e), echo_stdout);
            }
        } else {
            let _ = controller.stop_component(kind).await;
        }
    }

    // Keep master service alive 24/7 until SCM sends Stop/Shutdown.
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
        }
    }

    controller.stop_all().await;
    let _ = ipc_task.await;
    logger::info("Arwan Diskless Service berhenti dengan bersih.", echo_stdout);
    Ok(())
}
