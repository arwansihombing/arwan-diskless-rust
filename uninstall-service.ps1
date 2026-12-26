#Requires -Version 5.1
param(
    [string]$OutputDir = "C:\ArwanBuild\output",
    [string]$ServiceName = "ArwanDisklessService",
    [switch]$DryRun,
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ExtraArgs
)

$ErrorActionPreference = "Stop"

if ($ExtraArgs -contains "--dry-run") { $DryRun = $true }

if (-not $DryRun) {
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
    if (-not $isAdmin) {
        throw "Administrator privileges are required when running without -DryRun."
    }
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - Uninstall Service" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan

if ($DryRun) {
    $serviceExe = Join-Path $OutputDir "arwan-diskless-service.exe"
    Write-Host "`n[DRY-RUN] No changes will be made to Windows Services." -ForegroundColor Yellow
    Write-Host "  Would stop and remove service : $ServiceName"
    Write-Host "  Would invoke                  : $serviceExe uninstall (fallback: sc.exe delete $ServiceName)"
    exit 0
}

$existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if (-not $existing) {
    Write-Host "Service '$ServiceName' tidak terdaftar. Tidak ada yang perlu dihapus." -ForegroundColor Yellow
    exit 0
}

$serviceExe = Join-Path $OutputDir "arwan-diskless-service.exe"
if (Test-Path $serviceExe) {
    & $serviceExe uninstall
    if ($LASTEXITCODE -ne 0) {
        Write-Host "Fallback ke Stop-Service + sc.exe delete..." -ForegroundColor Yellow
        Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
        sc.exe delete $ServiceName | Out-Null
    }
} else {
    Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
    sc.exe delete $ServiceName | Out-Null
}

Start-Sleep -Seconds 2
$check = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($check) {
    Write-Host "PERINGATAN: Service '$ServiceName' masih berstatus $($check.Status) (mungkin menunggu semua handle tertutup / reboot)." -ForegroundColor Yellow
} else {
    Write-Host "Service '$ServiceName' berhasil dihapus sepenuhnya." -ForegroundColor Green
}
