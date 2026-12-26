#Requires -Version 5.1
param(
    [string]$OutputDir = "C:\ArwanBuild\output",
    [string]$ServiceName = "ArwanDisklessService",
    [switch]$DryRun,
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ExtraArgs
)

$ErrorActionPreference = "Stop"

# Also accept '--dry-run' style flag passed as positional argument
if ($ExtraArgs -contains "--dry-run") { $DryRun = $true }

if (-not $DryRun) {
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
    if (-not $isAdmin) {
        throw "Administrator privileges are required when running without -DryRun."
    }
}

$serviceExe = Join-Path $OutputDir "arwan-diskless-service.exe"
$consoleExe = Join-Path $OutputDir "arwan-diskless-console.exe"

if (-not (Test-Path $serviceExe)) {
    $fallback = Join-Path $PSScriptRoot "target\x86_64-pc-windows-msvc\release\arwan-diskless-service.exe"
    if (Test-Path $fallback) {
        $serviceExe = $fallback
        $consoleExe = Join-Path $PSScriptRoot "target\x86_64-pc-windows-msvc\release\arwan-diskless-console.exe"
    } else {
        throw "arwan-diskless-service.exe tidak ditemukan di $OutputDir maupun target release. Jalankan .\build-release.ps1 terlebih dahulu."
    }
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - Install Service" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "Binary: $serviceExe"

if ($DryRun) {
    Write-Host "`n[DRY-RUN] No changes will be made to Windows Services or Firewall." -ForegroundColor Yellow
    Write-Host "  Would reinstall/register service : $ServiceName ($serviceExe install)"
    Write-Host "  Would set StartupType            : Automatic"
    Write-Host "  Would ensure firewall rules      : UDP 67, UDP 69, TCP 8080, TCP 3260"
    Write-Host "  Would start and verify service   : Start-Service $ServiceName"
    Write-Host "  Console binary                   : $consoleExe"
    exit 0
}

$existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($existing) {
    Write-Host "`nService '$ServiceName' sudah terdaftar. Menghentikan dan mendaftarkan ulang..." -ForegroundColor Yellow
    if ($existing.Status -ne "Stopped") {
        Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 2
    }
    & $serviceExe uninstall
    if ($LASTEXITCODE -ne 0) {
        sc.exe delete $ServiceName | Out-Null
    }
    Start-Sleep -Seconds 1
}

Write-Host "`n[1/4] Mendaftarkan Windows Service '$ServiceName'..." -ForegroundColor Yellow
& $serviceExe install
if ($LASTEXITCODE -ne 0) {
    throw "Gagal mendaftarkan service (exit $LASTEXITCODE)."
}

Write-Host "`n[2/4] Memastikan StartType = Automatic & Firewall UDP 67/69..." -ForegroundColor Yellow
Set-Service -Name $ServiceName -StartupType Automatic

# Inbound firewall rules for PXE DHCP (UDP 67), TFTP (UDP 69), HTTP Boot (TCP 8080), and iSCSI (TCP 3260)
foreach ($rule in @(
    @{ Name = "ArwanDiskless-DHCP-UDP67"; Proto = "UDP"; Port = 67 },
    @{ Name = "ArwanDiskless-TFTP-UDP69"; Proto = "UDP"; Port = 69 },
    @{ Name = "ArwanDiskless-HTTP-TCP8080"; Proto = "TCP"; Port = 8080 },
    @{ Name = "ArwanDiskless-ISCSI-TCP3260"; Proto = "TCP"; Port = 3260 }
)) {
    if (-not (Get-NetFirewallRule -DisplayName $rule.Name -ErrorAction SilentlyContinue)) {
        New-NetFirewallRule -DisplayName $rule.Name -Direction Inbound -Action Allow -Protocol $rule.Proto -LocalPort $rule.Port -Program $serviceExe -Profile Any | Out-Null
    }
}

Write-Host "`n[3/4] Menjalankan service '$ServiceName'..." -ForegroundColor Yellow
Start-Service -Name $ServiceName

# Tunggu sebentar hingga pipe IPC siap
Start-Sleep -Seconds 2

Write-Host "`n[4/4] Memverifikasi status service..." -ForegroundColor Yellow
$svc = Get-Service -Name $ServiceName
$svc | Format-Table Name, Status, StartType, DisplayName -AutoSize

if ($svc.Status -ne "Running" -or $svc.StartType -ne "Automatic") {
    throw "Verifikasi gagal: Status=$($svc.Status), StartType=$($svc.StartType)"
}

Write-Host "`nUji koneksi IPC named pipe:" -ForegroundColor Yellow
& $serviceExe status

Write-Host "`n========================================" -ForegroundColor Green
Write-Host "  INSTALL SUKSES" -ForegroundColor Green
Write-Host "========================================" -ForegroundColor Green
Write-Host "Log file : C:\ProgramData\ArwanDiskless\service.log"
Write-Host "IPC pipe : \\.\pipe\arwan-diskless"
Write-Host "`nUntuk membuka management console, jalankan:" -ForegroundColor Cyan
Write-Host "  `"$consoleExe`"" -ForegroundColor White
