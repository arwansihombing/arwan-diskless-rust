#Requires -Version 5.1
<#
.SYNOPSIS
    Pre-flight readiness check for Arwan Diskless production trial.
.DESCRIPTION
    Runs cheapest checks first, prints PASS/WARN/FAIL per item, writes a timestamped
    log under logs/pre-flight-<timestamp>.log, and exits non-zero if any FAIL occurs.
    Supports -Fix (with -DryRun) for SAFE fixes only (service start, firewall rules,
    missing config dirs). Never touches physical disks or runs chkdsk/diskpart/format.
#>
param(
    [switch]$Fix,
    [switch]$DryRun,
    [switch]$AllowServerOS,
    [string]$DataDir = "C:\ProgramData\ArwanDiskless",
    [string]$ServiceName = "ArwanDisklessService"
)

$ErrorActionPreference = "Continue"
$repoRoot = Split-Path -Parent $PSScriptRoot
$logDir = Join-Path $repoRoot "logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$timestamp = Get-Date -Format "yyyyMMdd-HHmmss"
$logFile = Join-Path $logDir "pre-flight-$timestamp.log"

$passCount = 0
$warnCount = 0
$failCount = 0

function Log-Result([string]$Status, [string]$Check, [string]$Detail) {
    $line = ("[{0,-4}] {1,-38} : {2}" -f $Status, $Check, $Detail)
    $color = switch ($Status) {
        "PASS" { "Green" }
        "WARN" { "Yellow" }
        "FAIL" { "Red" }
        default { "White" }
    }
    Write-Host $line -ForegroundColor $color
    Add-Content -Path $logFile -Value $line -Encoding UTF8
    switch ($Status) {
        "PASS" { $script:passCount++ }
        "WARN" { $script:warnCount++ }
        "FAIL" { $script:failCount++ }
    }
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - Pre-Flight Check" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "Log file: $logFile"
if ($Fix) { Write-Host "Mode    : FIX (DryRun=$DryRun) — safe fixes only (no disk ops)" -ForegroundColor Yellow }
Write-Host ""

# 1. Administrator check
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)
if ($isAdmin) {
    Log-Result "PASS" "Administrator privileges" "Running elevated"
} else {
    Log-Result "FAIL" "Administrator privileges" "Re-run PowerShell as Administrator"
}

# 2. Windows OS version (Win11 Pro preferred vs Windows Server caveat)
$os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
if ($os) {
    $caption = $os.Caption
    $isServer = ($caption -match "Server") -or ($os.ProductType -ne 1)
    if ($isServer) {
        if ($AllowServerOS) {
            Log-Result "WARN" "Windows OS version" "$caption (acknowledged via -AllowServerOS; note game-runtime mismatch caveat vs Win11 client)"
        } else {
            Log-Result "WARN" "Windows OS version" "$caption — Windows 11 Pro recommended to match client OS game runtimes. Pass -AllowServerOS to acknowledge."
        }
    } else {
        Log-Result "PASS" "Windows OS version" "$caption (matches client OS strategy)"
    }
} else {
    Log-Result "FAIL" "Windows OS version" "Unable to query Win32_OperatingSystem"
}

# 3. UEFI mode
$fw = $env:firmware_type
if (-not $fw) {
    $pe = (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Control" -Name "PEFirmwareType" -ErrorAction SilentlyContinue).PEFirmwareType
    $fw = if ($pe -eq 2) { "UEFI" } elseif ($pe -eq 1) { "Legacy" } else { "Unknown" }
}
if ($fw -eq "UEFI") {
    Log-Result "PASS" "Firmware mode (UEFI)" "UEFI"
} else {
    Log-Result "FAIL" "Firmware mode (UEFI)" "Detected '$fw' — UEFI required for Secure Boot / Win11"
}

# 4. Secure Boot ON
try {
    $sb = Confirm-SecureBootUEFI
    if ($sb) { Log-Result "PASS" "Secure Boot" "ON" }
    else { Log-Result "FAIL" "Secure Boot" "OFF — enable Secure Boot in BIOS" }
} catch {
    Log-Result "WARN" "Secure Boot" "Cannot verify ($($_.Exception.Message))"
}

# 5. TPM 2.0 present & ready
try {
    $tpm = Get-Tpm -ErrorAction Stop
    if ($tpm.TpmPresent -and $tpm.TpmReady) {
        Log-Result "PASS" "TPM 2.0" "Present=$($tpm.TpmPresent), Ready=$($tpm.TpmReady)"
    } else {
        Log-Result "FAIL" "TPM 2.0" "Present=$($tpm.TpmPresent), Ready=$($tpm.TpmReady)"
    }
} catch {
    Log-Result "WARN" "TPM 2.0" "Cannot query Get-Tpm ($($_.Exception.Message))"
}

# 6. VT-x / AMD-V virtualization enabled
$cpu = Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
if ($cpu -and $cpu.VirtualizationFirmwareEnabled) {
    Log-Result "PASS" "Virtualization (VT-x/AMD-V)" "Enabled"
} else {
    $cs = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue
    if ($cs -and $cs.HypervisorPresent) {
        Log-Result "PASS" "Virtualization (VT-x/AMD-V)" "Hypervisor present"
    } else {
        Log-Result "FAIL" "Virtualization (VT-x/AMD-V)" "Not enabled in firmware (required for HVCI/VBS)"
    }
}

# 7. RAM >= 16 GB
$csInfo = Get-CimInstance Win32_ComputerSystem -ErrorAction SilentlyContinue
$ramGb = if ($csInfo) { [math]::Round($csInfo.TotalPhysicalMemory / 1GB, 1) } else { 0 }
if ($ramGb -ge 15.5) {
    Log-Result "PASS" "System RAM (>= 16 GB)" "$ramGb GB"
} else {
    Log-Result "FAIL" "System RAM (>= 16 GB)" "$ramGb GB (minimum 16 GB recommended)"
}

# 8. Physical volumes >= 3 & report health
$vols = @(Get-Volume -ErrorAction SilentlyContinue | Where-Object { $_.DriveLetter })
if ($vols.Count -ge 3) {
    Log-Result "PASS" "Volume count (>= 3)" "$($vols.Count) volume(s) detected"
} else {
    Log-Result "FAIL" "Volume count (>= 3)" "$($vols.Count) volume(s) detected (need Master, Write-back, OS/Game)"
}
foreach ($v in $vols) {
    $sizeGb = [math]::Round($v.Size / 1GB, 1)
    if ($v.HealthStatus -eq "Healthy") {
        Log-Result "PASS" "Volume $($v.DriveLetter): health" "$($v.FileSystemLabel) ($sizeGb GB, $($v.HealthStatus))"
    } else {
        Log-Result "WARN" "Volume $($v.DriveLetter): health" "$($v.FileSystemLabel) ($sizeGb GB, $($v.HealthStatus)) — review manually (never auto-run chkdsk)"
    }
}

# 9. config/disks.json role separation check
$disksJsonPath = Join-Path $repoRoot "config\disks.json"
if (Test-Path $disksJsonPath) {
    try {
        $dc = Get-Content $disksJsonPath -Raw | ConvertFrom-Json
        $masters = @($dc.disks | Where-Object { $_.role -eq "master_image" } | ForEach-Object { $_.drive_letter })
        $wbs = @($dc.disks | Where-Object { $_.role -eq "write_back" } | ForEach-Object { $_.drive_letter })
        $overlap = @($masters | Where-Object { $wbs -contains $_ })
        if ($overlap.Count -gt 0) {
            Log-Result "FAIL" "disks.json separation" "Master Image and Write-back share disk(s): $($overlap -join ', ')"
        } elseif ($masters.Count -eq 0 -or $wbs.Count -eq 0) {
            Log-Result "WARN" "disks.json separation" "Assign both master_image (found=$($masters.Count)) and write_back (found=$($wbs.Count)) in Console -> Disk Management"
        } else {
            Log-Result "PASS" "disks.json separation" "Master=$($masters -join ','), Write-back=$($wbs -join ',')"
        }
    } catch {
        Log-Result "FAIL" "disks.json separation" "Invalid JSON: $($_.Exception.Message)"
    }
} else {
    Log-Result "WARN" "disks.json separation" "config\disks.json not found — configure in Console -> Disk Management"
}

# 10. NIC manifest validation gate
$validator = Join-Path $PSScriptRoot "validate-manifest.ps1"
if (Test-Path $validator) {
    & powershell -NoProfile -ExecutionPolicy Bypass -File $validator | Out-Null
    if ($LASTEXITCODE -eq 0) {
        Log-Result "PASS" "NIC manifest validation" "validate-manifest.ps1 exit 0"
    } else {
        Log-Result "FAIL" "NIC manifest validation" "validate-manifest.ps1 failed — add official vendor NIC binaries & SHA-256 hashes"
    }
} else {
    Log-Result "WARN" "NIC manifest validation" "scripts\validate-manifest.ps1 not found (merge PR #1 or copy validator script)"
}

# Load service config (with defaults)
$cfgPath = Join-Path $DataDir "config.json"
$httpRoot = Join-Path $DataDir "httpboot"
$tftpRoot = Join-Path $DataDir "tftpboot"
$imagesDir = Join-Path $DataDir "images"
$wbDir = Join-Path $DataDir "writeback"
$dhcpStart = "192.168.8.100"
$dhcpEnd = "192.168.8.199"
if (Test-Path $cfgPath) {
    try {
        $cfg = Get-Content $cfgPath -Raw | ConvertFrom-Json
        if ($cfg.http_root) { $httpRoot = $cfg.http_root }
        if ($cfg.tftp_root) { $tftpRoot = $cfg.tftp_root }
        if ($cfg.images_dir) { $imagesDir = $cfg.images_dir }
        if ($cfg.writeback_dir) { $wbDir = $cfg.writeback_dir }
        if ($cfg.dhcp_pool_start) { $dhcpStart = $cfg.dhcp_pool_start }
        if ($cfg.dhcp_pool_end) { $dhcpEnd = $cfg.dhcp_pool_end }
    } catch {}
}

# Safe -Fix candidate: ensure required directories exist
if ($Fix) {
    foreach ($d in @($DataDir, (Join-Path $httpRoot "efi"), (Join-Path $httpRoot "wim"), $tftpRoot, $imagesDir, $wbDir)) {
        if (-not (Test-Path $d)) {
            if ($DryRun) {
                Write-Host "[FIX DRY-RUN] Would create directory: $d" -ForegroundColor Yellow
            } else {
                New-Item -ItemType Directory -Path $d -Force | Out-Null
                Write-Host "[FIX] Created directory: $d" -ForegroundColor Green
            }
        }
    }
}

# 11. boot.wim and bootmgfw.efi
$bootWim = Join-Path $httpRoot "wim\boot.wim"
if (Test-Path $bootWim -PathType Leaf) {
    Log-Result "PASS" "boot.wim exists" "$bootWim"
} else {
    Log-Result "FAIL" "boot.wim exists" "Missing $bootWim (place Win11 WinPE boot.wim)"
}
$efiHttp = Join-Path $httpRoot "efi\bootmgfw.efi"
$efiTftp = Join-Path $tftpRoot "bootmgfw.efi"
if ((Test-Path $efiHttp -PathType Leaf) -and (Test-Path $efiTftp -PathType Leaf)) {
    Log-Result "PASS" "bootmgfw.efi exists" "Present in both httpboot\efi and tftpboot"
} else {
    Log-Result "FAIL" "bootmgfw.efi exists" "Missing in httpboot\efi ($(Test-Path $efiHttp)) or tftpboot ($(Test-Path $efiTftp))"
}

# 12. Active master image validation (Task 8D)
$imagesJsonPath = Join-Path $DataDir "images.json"
if (Test-Path $imagesJsonPath) {
    try {
        $imgs = @(Get-Content $imagesJsonPath -Raw | ConvertFrom-Json)
        $active = $imgs | Where-Object { $_.active -eq $true } | Select-Object -First 1
        if (-not $active) {
            Log-Result "FAIL" "Active master image" "No active master image. Capture and Set Active first (see capture-workflow.md)."
        } else {
            $imgPath = [string]$active.file_path
            $ext = [System.IO.Path]::GetExtension($imgPath).ToLowerInvariant()
            if ($ext -eq ".wim" -or $ext -eq ".vhdx") {
                Log-Result "FAIL" "Active master image" "Active image '$imgPath' is $ext — must be flat .raw (see runbook 'Master image format')."
            } elseif (-not (Test-Path -LiteralPath $imgPath -PathType Leaf)) {
                Log-Result "FAIL" "Active master image" "Active image file missing: $imgPath"
            } else {
                $len = (Get-Item -LiteralPath $imgPath).Length
                if ($len -lt 1GB) {
                    Log-Result "WARN" "Active master image" "$imgPath is $([math]::Round($len / 1MB, 1)) MiB (< 1 GB — possible test file!)"
                } else {
                    Log-Result "PASS" "Active master image" "$imgPath ($([math]::Round($len / 1GB, 1)) GiB)"
                }
            }
        }
    } catch {
        Log-Result "FAIL" "Active master image" "Invalid JSON in $imagesJsonPath"
    }
} else {
    Log-Result "FAIL" "Active master image" "No active master image. Capture and Set Active first (see capture-workflow.md)."
}

# 13. Service status (+ safe -Fix)
$svc = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($svc -and $svc.Status -eq "Running") {
    Log-Result "PASS" "Service ($ServiceName)" "Running (StartType=$($svc.StartType))"
} else {
    if ($Fix -and $svc) {
        if ($DryRun) {
            Write-Host "[FIX DRY-RUN] Would run: Start-Service -Name $ServiceName" -ForegroundColor Yellow
        } else {
            Start-Service -Name $ServiceName -ErrorAction SilentlyContinue
            Write-Host "[FIX] Started service $ServiceName" -ForegroundColor Green
        }
    }
    $state = if ($svc) { $svc.Status } else { "Not Installed" }
    Log-Result "FAIL" "Service ($ServiceName)" "$state"
}

# 14. Firewall ports (UDP 67, UDP 69, TCP 8080, TCP 3260)
$requiredRules = @(
    @{ Name = "ArwanDiskless-DHCP-UDP67"; Proto = "UDP"; Port = 67 },
    @{ Name = "ArwanDiskless-TFTP-UDP69"; Proto = "UDP"; Port = 69 },
    @{ Name = "ArwanDiskless-HTTP-TCP8080"; Proto = "TCP"; Port = 8080 },
    @{ Name = "ArwanDiskless-ISCSI-TCP3260"; Proto = "TCP"; Port = 3260 }
)
$svcExe = "C:\ArwanBuild\output\arwan-diskless-service.exe"
foreach ($r in $requiredRules) {
    $existing = Get-NetFirewallRule -DisplayName $r.Name -ErrorAction SilentlyContinue
    if ($existing) {
        Log-Result "PASS" "Firewall $($r.Proto) $($r.Port)" "$($r.Name) present"
    } else {
        if ($Fix -and $isAdmin) {
            if ($DryRun) {
                Write-Host "[FIX DRY-RUN] Would add firewall rule $($r.Name) ($($r.Proto) $($r.Port))" -ForegroundColor Yellow
            } elseif (Test-Path $svcExe) {
                New-NetFirewallRule -DisplayName $r.Name -Direction Inbound -Action Allow -Protocol $r.Proto -LocalPort $r.Port -Program $svcExe -Profile Any | Out-Null
                Write-Host "[FIX] Added firewall rule $($r.Name)" -ForegroundColor Green
            }
        }
        Log-Result "FAIL" "Firewall $($r.Proto) $($r.Port)" "Rule $($r.Name) missing"
    }
}

# 15. DHCP pool range sanity
try {
    $sBytes = ([System.Net.IPAddress]::Parse($dhcpStart)).GetAddressBytes()
    $eBytes = ([System.Net.IPAddress]::Parse($dhcpEnd)).GetAddressBytes()
    [array]::Reverse($sBytes); [array]::Reverse($eBytes)
    $sVal = [BitConverter]::ToUInt32($sBytes, 0)
    $eVal = [BitConverter]::ToUInt32($eBytes, 0)
    $free = if ($eVal -ge $sVal) { ($eVal - $sVal + 1) } else { 0 }
    if ($free -ge 1) {
        Log-Result "PASS" "DHCP scope pool" "$dhcpStart - $dhcpEnd ($free address(es))"
    } else {
        Log-Result "FAIL" "DHCP scope pool" "Invalid/empty pool: $dhcpStart - $dhcpEnd"
    }
} catch {
    Log-Result "FAIL" "DHCP scope pool" "Could not parse pool ($dhcpStart - $dhcpEnd)"
}

Write-Host ""
Write-Host "Summary: PASS=$passCount | WARN=$warnCount | FAIL=$failCount" -ForegroundColor Cyan
Write-Host "Log saved to: $logFile"
if ($failCount -gt 0) {
    exit 1
}
exit 0
