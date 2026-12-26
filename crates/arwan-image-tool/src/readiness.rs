//! Pre-upload readiness checker & safe preparer for a Windows 10/11 client SSD
//! before capturing and uploading it as an Arwan Diskless master image.
//!
//! Never bypasses Secure Boot, TPM 2.0, HVCI, or Vanguard.

use std::fs;
use std::path::Path;
use std::process::Command;

pub const CLIENT_INSTALL_DIR: &str = r"C:\ArwanClient";

pub fn check_client_readiness() -> Result<String, String> {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$os = (Get-CimInstance Win32_OperatingSystem).Caption
$sb = try { Confirm-SecureBootUEFI } catch { "Unknown/Legacy" }
$tpm = try { $t = Get-Tpm; "Present=$($t.TpmPresent) Ready=$($t.TpmReady)" } catch { "Unknown" }
$vbs = try { $dg = Get-CimInstance -Namespace root/Microsoft/Windows/DeviceGuard -ClassName Win32_DeviceGuard; "VBS=$($dg.VirtualizationBasedSecurityStatus)" } catch { "Unknown" }
$iscsi = Get-Service MSiSCSI
$iscsiState = if ($iscsi) { "Status=$($iscsi.Status) StartType=$($iscsi.StartType)" } else { "MISSING" }
$hiber = Test-Path "C:\hiberfil.sys"
$nic = @(Get-NetAdapter | Where-Object { $_.Status -eq 'Up' -and $_.Virtual -eq $false } | ForEach-Object { "$($_.InterfaceDescription) [$($_.MacAddress)]" }) -join "; "
$agent = Test-Path "C:\ArwanClient\arwan-client-agent.exe"
$agentTask = Get-ScheduledTask -TaskName "ArwanClientAgent" -ErrorAction SilentlyContinue
$rdExe = (Test-Path "C:\Program Files\RustDesk\rustdesk.exe") -or (Test-Path "$env:LOCALAPPDATA\Programs\RustDesk\rustdesk.exe")
$rdSvc = Get-Service -Name RustDesk -ErrorAction SilentlyContinue
$rdState = if ($rdSvc) { "Status=$($rdSvc.Status) StartType=$($rdSvc.StartType)" } else { "BELUM ADA SERVICE" }
$pagefile = Test-Path "C:\pagefile.sys"

Write-Output "=== AUDIT KESIAPAN IMAGE WINDOWS CLIENT (DISKLESS) ==="
Write-Output "[INFO] OS               : $os"
Write-Output "[$(if ($sb -eq $true) {'OK'} else {'CEK'})] Secure Boot       : $sb"
Write-Output "[INFO] TPM 2.0          : $tpm"
Write-Output "[INFO] HVCI / VBS       : $vbs"
Write-Output "[$(if ($iscsi -and $iscsi.StartType -eq 'Automatic') {'OK'} else {'PERLU'})] MSiSCSI Service   : $iscsiState"
Write-Output "[$(if (-not $hiber) {'OK'} else {'PERLU'})] hiberfil.sys      : $(if ($hiber) {'ADA (matikan: powercfg /h off)'} else {'Bersih (mati)'})"
Write-Output "[INFO] pagefile.sys     : $(if ($pagefile) {'ADA (atur ukuran minimal untuk hemat WB)'} else {'Tidak ada'})"
Write-Output "[$(if ($nic) {'OK'} else {'PERLU'})] NIC Fisik Aktif   : $nic"
Write-Output "[$(if ($agent) {'OK'} else {'PERLU'})] Arwan Client Agent: $(if ($agent) {'Terpasang di C:\ArwanClient'} else {'Belum disalin'})"
Write-Output "[$(if ($agentTask) {'OK'} else {'PERLU'})] Auto-Start Task   : $(if ($agentTask) {'ArwanClientAgent (ONLOGON)'} else {'Belum dibuat'})"
Write-Output "[$(if ($rdExe -and $rdSvc -and $rdSvc.StartType -eq 'Automatic') {'OK'} else {'PERLU'})] RustDesk + Service: EXE=$(if ($rdExe) {'Ada'} else {'Belum'}) | $rdState"
Write-Output ""
Write-Output "Pastikan MSiSCSI, hiberfil.sys, Arwan Client Agent, Auto-Start Task, dan RustDesk Service berstatus [OK] sebelum capture & upload!"
"#;

    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("Gagal audit kesiapan client: {}", e))?;

    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn enable_msiscsi_automatic() -> Result<String, String> {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Set-Service -Name MSiSCSI -StartupType Automatic; Start-Service -Name MSiSCSI -ErrorAction SilentlyContinue; (Get-Service MSiSCSI | Select-Object Name,Status,StartType | Format-List | Out-String).Trim()",
        ])
        .output()
        .map_err(|e| format!("Gagal mengaktifkan MSiSCSI: {}", e))?;
    if out.status.success() {
        Ok(format!(
            "MSiSCSI diset Automatic (siap mount LUN 0/1/2+ saat boot!):\n{}",
            String::from_utf8_lossy(&out.stdout)
        ))
    } else {
        Err(format!(
            "Gagal (jalankan sebagai Administrator): {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

pub fn disable_hibernation() -> Result<String, String> {
    let out = Command::new("powercfg")
        .args(["/h", "off"])
        .output()
        .map_err(|e| format!("Gagal menjalankan powercfg /h off: {}", e))?;
    if out.status.success() {
        Ok("Hibernate & Fast Startup dimatikan (hiberfil.sys dihapus — aman untuk NTFS read-only & hemat ukuran image!).".to_string())
    } else {
        Err(format!(
            "powercfg gagal (jalankan sebagai Administrator): {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Copies `arwan-client-agent.exe` into `C:\ArwanClient\` inside the prepared client OS.
pub fn bundle_client_agent_into_os() -> Result<String, String> {
    let mut src_candidates = Vec::new();
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            src_candidates.push(dir.join("arwan-client-agent.exe"));
        }
    }
    src_candidates.push(Path::new(r"C:\ArwanBuild\output\arwan-client-agent.exe").to_path_buf());

    let Some(src) = src_candidates.into_iter().find(|p| p.is_file()) else {
        return Err("arwan-client-agent.exe tidak ditemukan di folder yang sama maupun C:\\ArwanBuild\\output\\".to_string());
    };

    fs::create_dir_all(CLIENT_INSTALL_DIR)
        .map_err(|e| format!("Gagal membuat {}: {}", CLIENT_INSTALL_DIR, e))?;
    let dst = Path::new(CLIENT_INSTALL_DIR).join("arwan-client-agent.exe");
    let copied = fs::copy(&src, &dst)
        .map_err(|e| format!("Gagal menyalin agent ke {}: {}", dst.display(), e))?;

    Ok(format!(
        "Berhasil memasukkan Arwan Client Agent ke image OS!\nSumber: {}\nTujuan: {} ({} bytes)",
        src.display(),
        dst.display(),
        copied
    ))
}

/// Registers Windows Scheduled Task `ArwanClientAgent` (ONLOGON) for automatic launch after client boot.
pub fn setup_agent_autostart_task() -> Result<String, String> {
    let exe_path = Path::new(CLIENT_INSTALL_DIR).join("arwan-client-agent.exe");
    if !exe_path.is_file() {
        return Err(format!(
            "{} belum ada. Klik 'Salin Agent ke C:\\ArwanClient' terlebih dahulu.",
            exe_path.display()
        ));
    }
    let out = Command::new("schtasks")
        .args([
            "/Create",
            "/TN",
            "ArwanClientAgent",
            "/TR",
            &format!("\"{}\"", exe_path.display()),
            "/SC",
            "ONLOGON",
            "/RL",
            "HIGHEST",
            "/F",
        ])
        .output()
        .map_err(|e| format!("Gagal menjalankan schtasks: {}", e))?;
    if out.status.success() {
        Ok(format!(
            "Scheduled Task 'ArwanClientAgent' (ONLOGON, HIGHEST) berhasil dibuat!\n{}",
            String::from_utf8_lossy(&out.stdout)
        ))
    } else {
        Err(format!(
            "schtasks gagal (jalankan sebagai Administrator): {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// Shows exact Sysprep instructions (never auto-reboots/shuts down the PC unexpectedly).
pub fn sysprep_info_text() -> Result<String, String> {
    let exists = Path::new(r"C:\Windows\System32\Sysprep\sysprep.exe").is_file();
    Ok(format!(
        "=== SYSPREP / SID HYGIENE (60 PC DARI 1 MASTER IMAGE) ===\n\
         Sysprep ditemukan: {}\n\
         \n\
         Kenapa penting?\n\
         Agar ke-60 client tidak memiliki Machine SID kembar yang bisa memicu bentrok domain/game/Windows Update.\n\
         \n\
         Jalankan perintah ini di PC Client MASTER HANYA setelah semua setup & tweak selesai:\n\
           C:\\Windows\\System32\\Sysprep\\sysprep.exe /generalize /oobe /shutdown\n\
         \n\
         Setelah PC mati, capture SSD Windows 11 ke .wim/.vhdx/.raw lalu upload via tab '4. Upload ke Server (LAN)'.\n\
         Saat tiap client boot pertama kali, Arwan Client Agent akan otomatis membantu set Hostname unik per station.",
        exists
    ))
}

/// Installs RustDesk via winget if absent, then installs & enables its background Windows Service.
pub fn install_and_enable_rustdesk_service() -> Result<String, String> {
    let script = r#"
$ErrorActionPreference = 'Continue'
$rdPaths = @("C:\Program Files\RustDesk\rustdesk.exe", "$env:LOCALAPPDATA\Programs\RustDesk\rustdesk.exe")
$exe = $rdPaths | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $exe) {
    Write-Output "[1/3] Menginstal RustDesk via winget..."
    winget install --id RustDesk.RustDesk --exact --silent --accept-package-agreements --accept-source-agreements
    Start-Sleep -Seconds 3
    $exe = $rdPaths | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $exe) {
    Write-Error "rustdesk.exe masih belum ditemukan setelah instalasi."
    exit 1
}
Write-Output "[2/3] Mengaktifkan RustDesk Windows Service ($exe)..."
& $exe --install-service
Start-Sleep -Seconds 2
Set-Service -Name RustDesk -StartupType Automatic -ErrorAction SilentlyContinue
Start-Service -Name RustDesk -ErrorAction SilentlyContinue
$svc = Get-Service -Name RustDesk -ErrorAction SilentlyContinue
Write-Output "[3/3] Status: $($svc.Status) | StartType: $($svc.StartType)"
Write-Output "RustDesk ID: $(& $exe --get-id)"
"#;
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("Gagal install/aktifkan RustDesk: {}", e))?;
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text)
    } else {
        Err(text)
    }
}
