//! Windows Service installation, removal, and status query helpers.

use arwan_shared::{
    decode_json_line, encode_json_line, format_uptime, load_ipc_token, IpcCommand, IpcPayload,
    IpcRequest, IpcResponse, IPC_PIPE_NAME, SERVICE_DESCRIPTION, SERVICE_DISPLAY_NAME,
    SERVICE_NAME,
};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::thread;
use std::time::{Duration, Instant};
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

pub fn install_service() -> Result<(), String> {
    let exe_path =
        std::env::current_exe().map_err(|e| format!("Gagal membaca path EXE: {}", e))?;

    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| format!("Gagal terhubung ke Service Control Manager (jalankan sebagai Administrator): {}", e))?;

    let service_info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe_path.clone(),
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };

    let service = match manager.create_service(
        &service_info,
        ServiceAccess::CHANGE_CONFIG | ServiceAccess::QUERY_STATUS,
    ) {
        Ok(s) => s,
        Err(e) => {
            return Err(format!(
                "Gagal mendaftarkan service {} (path: {}): {}",
                SERVICE_NAME,
                exe_path.display(),
                e
            ));
        }
    };

    let _ = service.set_description(SERVICE_DESCRIPTION);

    // Configure automatic restart after 5s on unexpected crash (24/7 uptime)
    let failure_actions = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(15),
            },
        ]),
    };
    let _ = service.update_failure_actions(failure_actions);

    println!(
        "Service '{}' berhasil didaftarkan (AutoStart, Recovery: Restart).",
        SERVICE_NAME
    );
    println!("Binary: {}", exe_path.display());
    Ok(())
}

pub fn uninstall_service() -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| format!("Gagal terhubung ke SCM (jalankan sebagai Administrator): {}", e))?;

    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::STOP | ServiceAccess::QUERY_STATUS | ServiceAccess::DELETE,
        )
        .map_err(|e| format!("Gagal membuka service {}: {}", SERVICE_NAME, e))?;

    let status = service
        .query_status()
        .map_err(|e| format!("Gagal membaca status service: {}", e))?;

    if status.current_state != ServiceState::Stopped {
        println!("Menghentikan service {}...", SERVICE_NAME);
        let _ = service.stop();

        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(st) = service.query_status() {
                if st.current_state == ServiceState::Stopped {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(300));
        }
    }

    service
        .delete()
        .map_err(|e| format!("Gagal menghapus service {}: {}", SERVICE_NAME, e))?;

    println!("Service '{}' berhasil dihapus.", SERVICE_NAME);
    Ok(())
}

pub fn print_status() -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| format!("Gagal terhubung ke SCM: {}", e))?;

    match manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        Ok(service) => {
            let st = service
                .query_status()
                .map_err(|e| format!("Gagal query status SCM: {}", e))?;
            println!("SCM Service : {}", SERVICE_NAME);
            println!("SCM State   : {:?}", st.current_state);
        }
        Err(e) => {
            println!("SCM Service : {} (tidak terdaftar / error: {})", SERVICE_NAME, e);
        }
    }

    let token = load_ipc_token()?;
    let req = IpcRequest {
        token,
        command: IpcCommand::GetStatus,
    };
    let line = encode_json_line(&req)?;

    let mut pipe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(IPC_PIPE_NAME)
        .map_err(|e| format!("Gagal membuka named pipe {}: {}", IPC_PIPE_NAME, e))?;

    pipe.write_all(line.as_bytes())
        .map_err(|e| format!("Gagal menulis ke pipe: {}", e))?;
    pipe.flush()
        .map_err(|e| format!("Gagal flush pipe: {}", e))?;

    let mut reader = BufReader::new(pipe);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("Gagal membaca respons pipe: {}", e))?;

    let resp: IpcResponse = decode_json_line(&resp_line)?;
    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| "Error IPC tidak diketahui".to_string()));
    }

    if let Some(IpcPayload::Status(s)) = resp.payload {
        println!("IPC Status  : TERHUBUNG ({})", IPC_PIPE_NAME);
        println!("Versi       : {}", s.version);
        println!("Tahap       : {}", s.stage);
        println!("PID         : {}", s.pid);
        println!("Uptime      : {}", format_uptime(s.uptime_secs));
        println!("Started At  : {}", s.started_at);
        println!("Log File    : {}", s.log_file);
        println!("Komponen    :");
        for c in s.components {
            println!("  - {:<28} [{}] {}", c.kind.display_name(), c.state, c.detail);
        }
    }

    Ok(())
}
