//! Local client hardware, MAC, IP, and Playnite process detector for `arwan-client-agent`.

use arwan_shared::http_client::http_get_bytes;
use arwan_shared::{BrandingConfig, ClientHardwareInfo};
use if_addrs::{get_if_addrs, IfAddr};
use std::process::Command;
use sysinfo::{Disks, System};

pub fn detect_primary_ip() -> String {
    if let Ok(addrs) = get_if_addrs() {
        for iface in addrs {
            if iface.is_loopback() {
                continue;
            }
            if let IfAddr::V4(v4) = iface.addr {
                if !v4.ip.is_loopback() && !v4.ip.is_link_local() && !v4.ip.is_unspecified() {
                    return v4.ip.to_string();
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

pub fn detect_primary_mac() -> String {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$nic = Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and $_.Virtual -eq $false } | Select-Object -First 1
if (-not $nic) { $nic = Get-NetAdapter | Where-Object { $_.Status -eq 'Up' } | Select-Object -First 1 }
if ($nic) { $nic.MacAddress.Replace('-', ':').ToUpper() }
"#;
    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    "00:00:00:00:00:00".to_string()
}

pub fn collect_client_hardware() -> ClientHardwareInfo {
    let (cpu, ram_mb) = match System::new_all() {
        Ok(mut sys) => {
            sys.refresh_memory();
            let c = sys
                .cpus()
                .first()
                .map(|x| x.brand().to_string())
                .unwrap_or_else(|| "Unknown CPU".to_string());
            (c, sys.total_memory() / (1024 * 1024))
        }
        Err(_) => ("Unknown CPU".to_string(), 0),
    };

    let mut disks = Vec::new();
    if let Ok(di) = Disks::new_with_refreshed_list() {
        for d in &di {
            let gb = d.total_space() as f64 / (1024.0 * 1024.0 * 1024.0);
            disks.push(format!("{} ({:.0} GB)", d.mount_point().to_string_lossy(), gb));
        }
    }

    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$bb = Get-CimInstance Win32_BaseBoard | Select-Object -First 1
$mb = if ($bb) { "$($bb.Manufacturer) $($bb.Product)".Trim() } else { "Unknown" }
$gpu = (Get-CimInstance Win32_VideoController | Select-Object -First 1).Name
$nic = (Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and $_.Virtual -eq $false } | Select-Object -First 1).InterfaceDescription
$pd = (Get-PhysicalDisk | ForEach-Object { "$($_.FriendlyName):$($_.HealthStatus)" }) -join "; "
Write-Output "MB=$mb"
Write-Output "GPU=$gpu"
Write-Output "NIC=$nic"
Write-Output "SMART=$pd"
"#;

    let mut motherboard = "Unknown".to_string();
    let mut gpu = "Unknown".to_string();
    let mut nic = "Unknown".to_string();
    let mut smart_status = "Unknown".to_string();

    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(v) = line.strip_prefix("MB=") {
                if !v.trim().is_empty() { motherboard = v.trim().to_string(); }
            } else if let Some(v) = line.strip_prefix("GPU=") {
                if !v.trim().is_empty() { gpu = v.trim().to_string(); }
            } else if let Some(v) = line.strip_prefix("NIC=") {
                if !v.trim().is_empty() { nic = v.trim().to_string(); }
            } else if let Some(v) = line.strip_prefix("SMART=") {
                if !v.trim().is_empty() { smart_status = v.trim().to_string(); }
            }
        }
    }

    ClientHardwareInfo {
        motherboard,
        cpu,
        ram_mb,
        nic,
        gpu,
        disks,
        smart_status,
        temps_summary: "Standar OS (sensor lengkap butuh SuperIO/BMC)".to_string(),
        voltage_summary: "Tidak diekspos Windows standar".to_string(),
    }
}

pub fn is_playnite_running() -> bool {
    let Ok(sys) = System::new_all() else {
        return false;
    };
    sys.processes().values().any(|p| {
        let name = p.name().to_string_lossy().to_ascii_lowercase();
        name.contains("playnite")
    })
}

pub fn find_rustdesk_exe() -> Option<String> {
    let candidates = [
        r"C:\Program Files\RustDesk\rustdesk.exe",
        r"C:\ArwanBuild\output\rustdesk.exe",
    ];
    for c in candidates {
        if std::path::Path::new(c).is_file() {
            return Some(c.to_string());
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = std::path::Path::new(&local_app)
            .join("Programs")
            .join("RustDesk")
            .join("rustdesk.exe");
        if p.is_file() {
            return Some(p.display().to_string());
        }
    }
    None
}

pub fn detect_rustdesk_id() -> Option<String> {
    let exe = find_rustdesk_exe()?;
    let out = Command::new(exe).arg("--get-id").output().ok()?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if id.is_empty() {
        None
    } else {
        Some(id)
    }
}

pub fn install_rustdesk_service() -> Result<String, String> {
    let Some(exe) = find_rustdesk_exe() else {
        return Err("rustdesk.exe belum terpasang di PC ini. Install RustDesk terlebih dahulu.".to_string());
    };
    let out = Command::new(&exe)
        .arg("--install-service")
        .output()
        .map_err(|e| format!("Gagal menjalankan rustdesk --install-service: {}", e))?;
    if out.status.success() {
        Ok("RustDesk Windows Service berhasil diaktifkan di background!".to_string())
    } else {
        Err(format!(
            "rustdesk --install-service selesai dengan kode {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Renames local Windows Computer Name to match assigned PC Station (takes effect after reboot).
pub fn rename_computer_name(new_name: &str) -> Result<String, String> {
    let safe: String = new_name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(15)
        .collect();
    if safe.is_empty() {
        return Err("Hostname tidak valid (hanya huruf/angka/strip, maks 15 karakter).".to_string());
    }
    let script = format!("Rename-Computer -NewName '{}' -Force", safe);
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .map_err(|e| format!("Gagal Rename-Computer: {}", e))?;
    if out.status.success() {
        Ok(format!("Nama PC dijadwalkan berubah menjadi '{safe}' (aktif setelah reboot)."))
    } else {
        Err(format!(
            "Rename-Computer gagal (jalankan sebagai Administrator): {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Safely applies uniform warnet desktop wallpaper, lock screen image, and Dark/Light theme
/// using standard Windows APIs/policies (100% compatible with Secure Boot & Vanguard).
pub fn apply_branding_policy(
    server_addr: &str,
    token: &str,
    branding: &BrandingConfig,
) -> Result<String, String> {
    if !branding.enabled {
        return Ok(String::new());
    }
    let dir = std::path::Path::new(r"C:\ArwanClient\branding");
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Gagal membuat folder branding lokal: {}", e))?;

    let mut applied = Vec::new();

    // 1. Dark / Light mode
    let theme_val = if branding.dark_mode { "0" } else { "1" };
    let _ = Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
            "/t",
            "REG_DWORD",
            "/d",
            theme_val,
            "/f",
        ])
        .output();
    let _ = Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "SystemUsesLightTheme",
            "/t",
            "REG_DWORD",
            "/d",
            theme_val,
            "/f",
        ])
        .output();
    applied.push(if branding.dark_mode { "Theme=Dark" } else { "Theme=Light" });

    // 2. Desktop wallpaper
    if !branding.wallpaper_file.trim().is_empty() {
        let (st, bytes) = http_get_bytes(
            server_addr,
            &format!("/api/branding/{}", branding.wallpaper_file.trim()),
            token,
        )?;
        if st == 200 && !bytes.is_empty() {
            let local_wp = dir.join(branding.wallpaper_file.trim());
            std::fs::write(&local_wp, &bytes)
                .map_err(|e| format!("Gagal simpan wallpaper: {}", e))?;
            let ps = format!(
                "Add-Type -TypeDefinition 'using System.Runtime.InteropServices; public class Wp {{ [DllImport(\"user32.dll\", CharSet=CharSet.Auto)] public static extern int SystemParametersInfo(int uAction, int uParam, string lpvParam, int fuWinIni); }}'; [Wp]::SystemParametersInfo(20, 0, '{}', 3) | Out-Null",
                local_wp.display()
            );
            let _ = Command::new("powershell")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
                .output();
            applied.push("Wallpaper=OK");
        }
    }

    // 3. Lock Screen image (requires Admin; safe policy key)
    if !branding.lockscreen_file.trim().is_empty() {
        let (st, bytes) = http_get_bytes(
            server_addr,
            &format!("/api/branding/{}", branding.lockscreen_file.trim()),
            token,
        )?;
        if st == 200 && !bytes.is_empty() {
            let local_ls = dir.join(branding.lockscreen_file.trim());
            std::fs::write(&local_ls, &bytes)
                .map_err(|e| format!("Gagal simpan lockscreen: {}", e))?;
            let _ = Command::new("reg")
                .args([
                    "add",
                    r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Personalization",
                    "/v",
                    "LockScreenImage",
                    "/t",
                    "REG_SZ",
                    "/d",
                    &local_ls.display().to_string(),
                    "/f",
                ])
                .output();
            applied.push("LockScreen=OK");
        }
    }

    Ok(applied.join(", "))
}

/// Applies standard Windows HKCU Task Manager policy (no kernel driver or hooks).
pub fn apply_task_manager_policy(disable: bool) -> Result<(), String> {
    let val = if disable { "1" } else { "0" };
    let out = Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Policies\System",
            "/v",
            "DisableTaskMgr",
            "/t",
            "REG_DWORD",
            "/d",
            val,
            "/f",
        ])
        .output()
        .map_err(|e| format!("Gagal mengatur DisableTaskMgr: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).to_string())
    }
}
