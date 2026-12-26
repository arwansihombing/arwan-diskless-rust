//! Safe Windows 10/11 gaming-cafe client tweaker for low RAM & low process count.
//!
//! Strictly preserves core OS stability, HVCI/VBS, TPM 2.0, Secure Boot,
//! Microsoft Store/VCRuntime/DirectX, audio, network, and Riot Vanguard (`vgk.sys`/`vgc`).

use std::process::Command;

#[derive(Debug, Clone)]
pub struct TweakOptions {
    pub disable_telemetry: bool,
    pub disable_sysmain_wsearch: bool,
    pub disable_spooler_maps: bool,
    pub disable_bg_apps_and_ads: bool,
    pub remove_safe_bloat_appx: bool,
    pub high_performance_power: bool,
    pub disable_gamedvr_recording: bool,
    pub disable_xbox_services: bool,
}

impl Default for TweakOptions {
    fn default() -> Self {
        Self {
            disable_telemetry: true,
            disable_sysmain_wsearch: true,
            disable_spooler_maps: true,
            disable_bg_apps_and_ads: true,
            remove_safe_bloat_appx: true,
            high_performance_power: true,
            disable_gamedvr_recording: true,
            disable_xbox_services: false, // opt-in so Game Pass / Xbox sign-in stays intact by default
        }
    }
}

fn run_ps(script: &str) -> Result<String, String> {
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("Gagal menjalankan PowerShell: {}", e))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if out.status.success() {
        Ok(stdout)
    } else if stderr.trim().is_empty() {
        Ok(stdout)
    } else {
        Err(format!("{}\n{}", stdout, stderr))
    }
}

pub fn measure_ram_and_processes() -> Result<String, String> {
    let script = r#"
$os = Get-CimInstance Win32_OperatingSystem
$totalMb = [math]::Round($os.TotalVisibleMemorySize / 1024, 0)
$freeMb = [math]::Round($os.FreePhysicalMemory / 1024, 0)
$usedMb = $totalMb - $freeMb
$procs = (Get-Process).Count
Write-Output "RAM Terpakai: $usedMb / $totalMb MB (Sisa: $freeMb MB) | Jumlah Proses: $procs"
"#;
    run_ps(script)
}

pub fn audit_tweaks() -> Result<String, String> {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
Write-Output "=== AUDIT TWEAK CLIENT (LOW RAM & PROSES) ==="
$os = Get-CimInstance Win32_OperatingSystem
$totalMb = [math]::Round($os.TotalVisibleMemorySize / 1024, 0)
$freeMb = [math]::Round($os.FreePhysicalMemory / 1024, 0)
$usedMb = $totalMb - $freeMb
Write-Output "Snapshot    : RAM $usedMb/$totalMb MB | Proses: $((Get-Process).Count)"
foreach ($svc in 'DiagTrack','dmwappushservice','SysMain','WSearch','Spooler','MapsBroker','XblAuthManager','XblGameSave','XboxNetApiSvc') {
    $s = Get-Service -Name $svc
    if ($s) {
        Write-Output ("  Service {0,-18}: Status={1,-8} StartType={2}" -f $svc, $s.Status, $s.StartType)
    } else {
        Write-Output ("  Service {0,-18}: (tidak terpasang)" -f $svc)
    }
}
$plan = (powercfg /getactivescheme) -join ' '
Write-Output "Power Plan  : $plan"
Write-Output "Catatan     : Vanguard (vgc/vgk), HVCI, TPM, Secure Boot, Store & DirectX TIDAK disentuh."
"#;
    run_ps(script)
}

pub fn apply_tweaks(opts: &TweakOptions) -> Result<String, String> {
    let before = measure_ram_and_processes().unwrap_or_default();
    let mut cmds = vec!["$ErrorActionPreference = 'SilentlyContinue'".to_string()];
    cmds.push("function Disable-SvcSafe([string]$n) { $s = Get-Service -Name $n -ErrorAction SilentlyContinue; if ($s) { Stop-Service -Name $n -Force -ErrorAction SilentlyContinue; Set-Service -Name $n -StartupType Disabled -ErrorAction SilentlyContinue; Write-Output \"[OK] Service disabled: $n\" } }".to_string());

    if opts.disable_telemetry {
        cmds.push("Disable-SvcSafe 'DiagTrack'".to_string());
        cmds.push("Disable-SvcSafe 'dmwappushservice'".to_string());
        cmds.push("New-Item -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\DataCollection' -Force | Out-Null; Set-ItemProperty -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\DataCollection' -Name AllowTelemetry -Type DWord -Value 0; Write-Output '[OK] Telemetry policy = 0'".to_string());
    }
    if opts.disable_sysmain_wsearch {
        cmds.push("Disable-SvcSafe 'SysMain'".to_string());
        cmds.push("Disable-SvcSafe 'WSearch'".to_string());
    }
    if opts.disable_spooler_maps {
        cmds.push("Disable-SvcSafe 'Spooler'".to_string());
        cmds.push("Disable-SvcSafe 'MapsBroker'".to_string());
    }
    if opts.disable_bg_apps_and_ads {
        cmds.push("New-Item -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\AppPrivacy' -Force | Out-Null; Set-ItemProperty -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\AppPrivacy' -Name LetAppsRunInBackground -Type DWord -Value 2; Write-Output '[OK] Background UWP apps disabled'".to_string());
        cmds.push("New-Item -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\CloudContent' -Force | Out-Null; Set-ItemProperty -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\CloudContent' -Name DisableWindowsConsumerFeatures -Type DWord -Value 1; Write-Output '[OK] Consumer suggestions disabled'".to_string());
        cmds.push("New-Item -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Dsh' -Force | Out-Null; Set-ItemProperty -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Dsh' -Name AllowNewsAndInterests -Type DWord -Value 0; Write-Output '[OK] Widgets/News disabled'".to_string());
    }
    if opts.disable_gamedvr_recording {
        cmds.push("New-Item -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\GameDVR' -Force | Out-Null; Set-ItemProperty -Path 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\GameDVR' -Name AllowGameDVR -Type DWord -Value 0; Write-Output '[OK] GameDVR background recording disabled'".to_string());
    }
    if opts.high_performance_power {
        cmds.push("powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c; Write-Output '[OK] Power Plan = High Performance'".to_string());
    }
    if opts.remove_safe_bloat_appx {
        cmds.push(r#"
$bloat = @(
    'Microsoft.BingNews','Microsoft.BingWeather','Microsoft.BingFinance','Microsoft.BingSports',
    'Clipchamp.Clipchamp','Microsoft.MicrosoftSolitaireCollection','Microsoft.Getstarted',
    'Microsoft.ZuneVideo','Microsoft.ZuneMusic','Microsoft.MixedReality.Portal',
    'Microsoft.WindowsFeedbackHub','Microsoft.People'
)
foreach ($p in $bloat) {
    Get-AppxPackage -AllUsers -Name $p | Remove-AppxPackage -AllUsers -ErrorAction SilentlyContinue
    Get-AppxProvisionedPackage -Online | Where-Object { $_.DisplayName -eq $p } | Remove-AppxProvisionedPackage -Online -ErrorAction SilentlyContinue
}
Write-Output '[OK] Safe consumer bloatware Appx dibersihkan (Store/Edge/WebView2/DirectX aman).'
"#.to_string());
    }
    if opts.disable_xbox_services {
        cmds.push("Disable-SvcSafe 'XblAuthManager'".to_string());
        cmds.push("Disable-SvcSafe 'XblGameSave'".to_string());
        cmds.push("Disable-SvcSafe 'XboxNetApiSvc'".to_string());
    }

    let script = cmds.join("\n");
    let log = run_ps(&script)?;
    let after = measure_ram_and_processes().unwrap_or_default();
    Ok(format!(
        "=== SEBELUM ===\n{before}\n=== HASIL TWEAK ===\n{log}\n=== SESUDAH ===\n{after}"
    ))
}

pub fn restore_safe_defaults() -> Result<String, String> {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
foreach ($item in @(
    @{ Name='SysMain'; Type='Automatic' },
    @{ Name='WSearch'; Type='Automatic' },
    @{ Name='Spooler'; Type='Automatic' },
    @{ Name='MapsBroker'; Type='Manual' },
    @{ Name='XblAuthManager'; Type='Manual' },
    @{ Name='XblGameSave'; Type='Manual' },
    @{ Name='XboxNetApiSvc'; Type='Manual' }
)) {
    $s = Get-Service -Name $item.Name -ErrorAction SilentlyContinue
    if ($s) {
        Set-Service -Name $item.Name -StartupType $item.Type -ErrorAction SilentlyContinue
        Write-Output "[OK] Pulihkan $($item.Name) -> $($item.Type)"
    }
}
Write-Output "Selesai memulihkan startup type service default."
"#;
    run_ps(script)
}
