#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$OutputDir = "C:\ArwanBuild\output",
    [string]$Target = "x86_64-pc-windows-msvc",
    [switch]$SkipPrereqInstall,
    [switch]$SkipManifestValidation
)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

function Refresh-EnvPath {
    $machinePath = [Environment]::GetEnvironmentVariable("Path", "Machine")
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
    $env:Path = "$cargoBin;$machinePath;$userPath"
}

function Test-MsvcInstalled {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $vcPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if (-not [string]::IsNullOrWhiteSpace($vcPath)) {
            return $true
        }
    }
    return ($null -ne (Get-Command link.exe -ErrorAction SilentlyContinue))
}

function Test-WindowsSdkInstalled {
    $kitsLib = "${env:ProgramFiles(x86)}\Windows Kits\10\Lib"
    if (-not (Test-Path $kitsLib)) {
        return $false
    }
    $versions = Get-ChildItem -Path $kitsLib -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^10\.0\.' }
    return ($versions.Count -gt 0)
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - Release Build" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan

# 1. Check Rust toolchain
Write-Host "`n[1/4] Memeriksa Rust toolchain..." -ForegroundColor Yellow
if (-not (Get-Command cargo -ErrorAction SilentlyContinue) -or -not (Get-Command rustup -ErrorAction SilentlyContinue)) {
    if ($SkipPrereqInstall) {
        throw "Rust toolchain tidak ditemukan dan -SkipPrereqInstall aktif."
    }
    Write-Host "Rust toolchain belum terpasang. Menginstal via winget/choco..." -ForegroundColor Yellow
    if (Get-Command winget -ErrorAction SilentlyContinue) {
        winget install --id Rustlang.Rustup --exact --silent --accept-package-agreements --accept-source-agreements
        if ($LASTEXITCODE -ne 0) { throw "Gagal menginstal Rustup via winget (exit $LASTEXITCODE)." }
    } elseif (Get-Command choco -ErrorAction SilentlyContinue) {
        choco install rustup.install -y
        if ($LASTEXITCODE -ne 0) { throw "Gagal menginstal Rustup via choco (exit $LASTEXITCODE)." }
    } else {
        throw "winget dan choco tidak tersedia. Instal Rustup manual dari https://rustup.rs"
    }
    Refresh-EnvPath
}

rustc --version
cargo --version

$installedTargets = rustup target list --installed
if ($installedTargets -notcontains $Target) {
    Write-Host "Menambahkan target $Target..." -ForegroundColor Yellow
    rustup target add $Target
    if ($LASTEXITCODE -ne 0) { throw "Gagal menambahkan target $Target." }
}

# 2. Check MSVC Build Tools & Windows SDK
Write-Host "`n[2/4] Memeriksa MSVC Build Tools & Windows SDK..." -ForegroundColor Yellow
$hasMsvc = Test-MsvcInstalled
$hasSdk = Test-WindowsSdkInstalled

Write-Host "  MSVC Build Tools : $hasMsvc"
Write-Host "  Windows SDK      : $hasSdk"

if (-not $hasMsvc -or -not $hasSdk) {
    if ($SkipPrereqInstall) {
        throw "MSVC Build Tools atau Windows SDK belum terpasang (MSVC=$hasMsvc, SDK=$hasSdk)."
    }
    Write-Host "Menginstal Visual Studio 2022 Build Tools + Windows SDK (proses ini memerlukan waktu beberapa menit)..." -ForegroundColor Yellow
    $vsOverride = "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
    if (Get-Command winget -ErrorAction SilentlyContinue) {
        winget install --id Microsoft.VisualStudio.2022.BuildTools --exact --accept-package-agreements --accept-source-agreements --override $vsOverride
        if ($LASTEXITCODE -ne 0) {
            throw "Gagal menginstal VS 2022 Build Tools via winget (exit $LASTEXITCODE)."
        }
    } elseif (Get-Command choco -ErrorAction SilentlyContinue) {
        choco install visualstudio2022buildtools --package-parameters "--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --norestart" -y
        if ($LASTEXITCODE -ne 0) {
            throw "Gagal menginstal VS 2022 Build Tools via choco (exit $LASTEXITCODE)."
        }
    } else {
        throw "winget dan choco tidak tersedia. Instal Visual Studio 2022 Build Tools (C++ workload + Windows SDK) secara manual."
    }

    Refresh-EnvPath
    $hasMsvc = Test-MsvcInstalled
    $hasSdk = Test-WindowsSdkInstalled
    if (-not $hasMsvc -or -not $hasSdk) {
        throw "Verifikasi pasca-instal gagal: MSVC=$hasMsvc, WindowsSDK=$hasSdk. Coba restart shell atau periksa Visual Studio Installer."
    }
}

# 3. Build release binaries
Write-Host "`n[3/4] Menjalankan cargo build --release --target $Target..." -ForegroundColor Yellow
cargo build --release --target $Target
if ($LASTEXITCODE -ne 0) {
    throw "cargo build gagal (exit $LASTEXITCODE)."
}

# 3.5. NIC Manifest validation gate (pre-packaging)
$validatorScript = Join-Path $PSScriptRoot "scripts\validate-manifest.ps1"
if ($SkipManifestValidation) {
    Write-Host "`n[3.5/4] SKIPPING NIC manifest validation (-SkipManifestValidation active — DEV BUILDS ONLY)." -ForegroundColor Yellow
} elseif (Test-Path $validatorScript) {
    Write-Host "`n[3.5/4] Menjalankan validasi manifest NIC (scripts\validate-manifest.ps1)..." -ForegroundColor Yellow
    & powershell -NoProfile -ExecutionPolicy Bypass -File $validatorScript
    if ($LASTEXITCODE -ne 0) {
        throw "NIC manifest validation failed (exit $LASTEXITCODE). Populate official vendor drivers/hashes or pass -SkipManifestValidation for dev builds."
    }
}

# 4. Copy EXEs to output directory
Write-Host "`n[4/4] Menyalin EXE ke $OutputDir..." -ForegroundColor Yellow
New-Item -ItemType Directory -Path $OutputDir -Force | Out-Null

$releaseDir = Join-Path $PSScriptRoot "target\$Target\release"
$binaries = @(
    "arwan-diskless-service.exe",
    "arwan-diskless-console.exe",
    "arwan-image-tool.exe",
    "arwan-client-agent.exe"
)

Write-Host "`n========================================" -ForegroundColor Green
Write-Host "  BUILD SUKSES - OUTPUT EXE" -ForegroundColor Green
Write-Host "========================================" -ForegroundColor Green

foreach ($bin in $binaries) {
    $src = Join-Path $releaseDir $bin
    if (-not (Test-Path $src)) {
        throw "Binary tidak ditemukan setelah build: $src"
    }
    $dst = Join-Path $OutputDir $bin
    Copy-Item -Path $src -Destination $dst -Force
    $info = Get-Item -Path $dst
    $sizeMb = [math]::Round($info.Length / 1MB, 2)
    Write-Host ("  {0}  ({1:N0} bytes / {2:N2} MB)" -f $info.FullName, $info.Length, $sizeMb) -ForegroundColor White
}

Write-Host "`nSelesai." -ForegroundColor Green
