#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$ManifestPath = "",
    [string]$BaseDir = ""
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($BaseDir)) {
    $BaseDir = Split-Path -Parent $PSScriptRoot
}
if ([string]::IsNullOrWhiteSpace($ManifestPath)) {
    $ManifestPath = Join-Path $BaseDir "drivers\nic\manifest.json"
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - NIC Manifest Gate" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "Manifest : $ManifestPath"
Write-Host "BaseDir  : $BaseDir"

if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
    Write-Host "[FAIL] Manifest file not found: $ManifestPath" -ForegroundColor Red
    exit 1
}

try {
    $manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json
} catch {
    Write-Host "[FAIL] Invalid JSON in manifest: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}

if (-not $manifest.drivers -or $manifest.drivers.Count -eq 0) {
    Write-Host "[FAIL] Manifest contains no driver entries." -ForegroundColor Red
    exit 1
}

$errors = New-Object System.Collections.Generic.List[string]
$warnings = New-Object System.Collections.Generic.List[string]
$placeholderLiteral = "REPLACE_WITH_OFFICIAL_VENDOR_SHA256"

foreach ($entry in $manifest.drivers) {
    $label = "$($entry.vendor) $($entry.model) (Tier $($entry.tier))"
    $relPath = [string]$entry.relative_path
    $expectedHash = ([string]$entry.sha256).Trim()
    $pciList = @($entry.pci_id)

    # Non-fatal warning if Tier 1 does not declare win11_ok: true
    if ($entry.tier -eq 1 -and -not ($entry.win11_ok -eq $true)) {
        $warnings.Add("[WARN] Tier 1 entry '$label' does not have win11_ok: true.")
    }

    if ([string]::IsNullOrWhiteSpace($relPath)) {
        $errors.Add("[FAIL] '$label' has an empty relative_path.")
        continue
    }

    if ($expectedHash -like "*$placeholderLiteral*" -or [string]::IsNullOrWhiteSpace($expectedHash)) {
        $errors.Add("[FAIL] '$label' still contains placeholder/empty sha256 ($placeholderLiteral).")
    }

    $fullPath = Join-Path $BaseDir ($relPath -replace '/', '\')
    if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
        $pciDesc = if ($pciList.Count -gt 0) { $pciList -join ", " } else { "<none>" }
        $errors.Add("[FAIL] '$label' missing file '$relPath' (unmatched PCI ID(s): $pciDesc).")
        continue
    }

    if ($pciList.Count -eq 0) {
        $errors.Add("[FAIL] '$label' declares zero PCI IDs.")
    }

    # Verify SHA-256 only when expected hash is not a placeholder
    if (-not [string]::IsNullOrWhiteSpace($expectedHash) -and $expectedHash -notlike "*$placeholderLiteral*") {
        $actualHash = (Get-FileHash -LiteralPath $fullPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash.ToLowerInvariant()) {
            $errors.Add("[FAIL] '$label' SHA-256 mismatch for '$relPath': expected $expectedHash, got $actualHash.")
        } else {
            Write-Host "  [OK] $label -> $relPath (SHA-256 verified)" -ForegroundColor Green
        }
    }
}

foreach ($w in $warnings) {
    Write-Host $w -ForegroundColor Yellow
}

if ($errors.Count -gt 0) {
    Write-Host "`nManifest validation FAILED ($($errors.Count) error(s), $($warnings.Count) warning(s)):" -ForegroundColor Red
    foreach ($e in $errors) {
        Write-Host "  $e" -ForegroundColor Red
    }
    Write-Host "`nUse -SkipManifestValidation in build-release.ps1 for dev builds only." -ForegroundColor Yellow
    exit 1
}

Write-Host "`n[PASS] Manifest validation passed ($($manifest.drivers.Count) entry/entries, $($warnings.Count) warning(s))." -ForegroundColor Green
exit 0
