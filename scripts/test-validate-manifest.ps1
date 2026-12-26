#Requires -Version 5.1
# Automated self-test for scripts/validate-manifest.ps1 (uses isolated temp fixtures only).
$ErrorActionPreference = "Stop"

$validator = Join-Path $PSScriptRoot "validate-manifest.ps1"
$tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) "arwan-manifest-test-$PID"
if (Test-Path $tmpRoot) { Remove-Item $tmpRoot -Recurse -Force }
New-Item -ItemType Directory -Path (Join-Path $tmpRoot "drivers\nic\tier1\realtek-rtl8168") -Force | Out-Null

$dummyInf = Join-Path $tmpRoot "drivers\nic\tier1\realtek-rtl8168\rt640x64.inf"
Set-Content -LiteralPath $dummyInf -Value "[Version]`nSignature=`$WINDOWS NT`$" -Encoding ASCII
$validHash = (Get-FileHash -LiteralPath $dummyInf -Algorithm SHA256).Hash.ToLowerInvariant()

function Invoke-Case([string]$Name, [object]$Obj, [bool]$ExpectPass) {
    $mp = Join-Path $tmpRoot "manifest-$($Name -replace '\W','_').json"
    $Obj | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $mp -Encoding UTF8
    & powershell -NoProfile -ExecutionPolicy Bypass -File $validator -ManifestPath $mp -BaseDir $tmpRoot | Out-Host
    $code = $LASTEXITCODE
    if ($ExpectPass -and $code -ne 0) {
        throw "Test case '$Name' FAILED: expected exit 0, got $code"
    }
    if (-not $ExpectPass -and $code -eq 0) {
        throw "Test case '$Name' FAILED: expected non-zero exit, got 0"
    }
    Write-Host ">>> CASE '$Name' PASSED (exit=$code)" -ForegroundColor Cyan
}

try {
    # (a) Placeholder hash -> MUST FAIL
    Invoke-Case -Name "placeholder_hash_fails" -ExpectPass $false -Obj @{
        schema_version = 1
        drivers = @(@{
            vendor = "Realtek"; model = "RTL8111"; pci_id = @("PCI\VEN_10EC&DEV_8168")
            driver_name = "rt640x64.inf"; version = "1.0"; tier = 1
            relative_path = "drivers/nic/tier1/realtek-rtl8168/rt640x64.inf"
            source_url = "https://example.invalid"; sha256 = "REPLACE_WITH_OFFICIAL_VENDOR_SHA256"
            win10_ok = $true; win11_ok = $true
        })
    }

    # (b) Valid hash + existing file -> MUST PASS
    Invoke-Case -Name "valid_hash_passes" -ExpectPass $true -Obj @{
        schema_version = 1
        drivers = @(@{
            vendor = "Realtek"; model = "RTL8111"; pci_id = @("PCI\VEN_10EC&DEV_8168")
            driver_name = "rt640x64.inf"; version = "1.0"; tier = 1
            relative_path = "drivers/nic/tier1/realtek-rtl8168/rt640x64.inf"
            source_url = "https://example.invalid"; sha256 = $validHash
            win10_ok = $true; win11_ok = $true
        })
    }

    # (c) Missing file -> MUST FAIL
    Invoke-Case -Name "missing_file_fails" -ExpectPass $false -Obj @{
        schema_version = 1
        drivers = @(@{
            vendor = "Intel"; model = "I219-V"; pci_id = @("PCI\VEN_8086&DEV_15B8")
            driver_name = "e1d68x64.inf"; version = "1.0"; tier = 1
            relative_path = "drivers/nic/tier1/intel-i219/e1d68x64.inf"
            source_url = "https://example.invalid"; sha256 = $validHash
            win10_ok = $true; win11_ok = $true
        })
    }

    Write-Host "`nALL 3 validate-manifest.ps1 TESTS PASSED!" -ForegroundColor Green
} finally {
    if (Test-Path $tmpRoot) { Remove-Item $tmpRoot -Recurse -Force }
}
