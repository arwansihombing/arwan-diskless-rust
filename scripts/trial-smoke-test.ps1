#Requires -Version 5.1
<#
.SYNOPSIS
    Server-side smoke test for the first physical client diskless boot.
.DESCRIPTION
    Captures baseline metrics, prompts admin to power on 1 client, polls IPC/log
    for up to 5 minutes, checks write-back activity, waits 60 seconds for stability,
    and prints PASS/FAIL per step plus triage hints on timeout.
#>
param(
    [int]$TimeoutSeconds = 300,
    [int]$StabilitySeconds = 60,
    [string]$DataDir = "C:\ProgramData\ArwanDiskless",
    [switch]$NonInteractive
)

$ErrorActionPreference = "Stop"

$tokenFile = Join-Path $DataDir "ipc.token"
$logFile = Join-Path $DataDir "service.log"
$wbDir = Join-Path $DataDir "writeback"

function Invoke-ArwanIpc([string]$Command) {
    $token = (Get-Content -LiteralPath $tokenFile -Raw).Trim()
    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream(".", "arwan-diskless", [System.IO.Pipes.PipeDirection]::InOut)
    $pipe.Connect(3000)
    $writer = New-Object System.IO.StreamWriter($pipe)
    $writer.AutoFlush = $true
    $reader = New-Object System.IO.StreamReader($pipe)
    $json = @{ token = $token; command = $Command } | ConvertTo-Json -Compress
    $writer.WriteLine($json)
    $resp = $reader.ReadLine() | ConvertFrom-Json
    $pipe.Dispose()
    return $resp
}

function Get-WbActivityCount {
    if (-not (Test-Path $wbDir)) { return 0 }
    return (Get-ChildItem -LiteralPath $wbDir -Recurse -File -ErrorAction SilentlyContinue | Measure-Object -Property Length -Sum).Sum
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - Trial Smoke Test" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan

# Step 1: Baseline
try {
    $statusBase = Invoke-ArwanIpc "GetStatus"
    $clientsBase = Invoke-ArwanIpc "ListClients"
    $baseLogCount = if (Test-Path $logFile) { (Get-Content $logFile).Count } else { 0 }
    $baseOnline = [int]$statusBase.payload.Status.clients_online
    $baseWbBytes = [int64](Get-WbActivityCount)
    $iscsiBase = ($statusBase.payload.Status.components | Where-Object { $_.kind -eq "Iscsi" }).detail
    Write-Host "[PASS] Step 1 - Baseline captured (online=$baseOnline, wb_bytes=$baseWbBytes, log_lines=$baseLogCount)" -ForegroundColor Green
    Write-Host "       iSCSI: $iscsiBase"
    if (Test-Path $logFile) {
        Write-Host "       Last 5 log lines:" -ForegroundColor DarkGray
        Get-Content $logFile -Tail 5 | ForEach-Object { Write-Host "         $_" -ForegroundColor DarkGray }
    }
} catch {
    Write-Host "[FAIL] Step 1 - Cannot reach ArwanDisklessService IPC: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}

# Step 2: Prompt admin to power on 1 client
$startTime = Get-Date
if (-not $NonInteractive) {
    Write-Host "`n>>> Power on 1 client now (timestamp: $($startTime.ToString('HH:mm:ss')))." -ForegroundColor Yellow
    Write-Host "    Watching IPC & service.log for up to $TimeoutSeconds seconds..."
}

# Step 3: Poll for client appearance (online count increase, new iSCSI login, or DHCP/PXE log)
$detected = $false
$detectReason = ""
$deadline = $startTime.AddSeconds($TimeoutSeconds)

while ((Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 3
    try {
        $st = Invoke-ArwanIpc "GetStatus"
        $onlineNow = [int]$st.payload.Status.clients_online
        if ($onlineNow -gt $baseOnline) {
            $detected = $true
            $detectReason = "clients_online increased ($baseOnline -> $onlineNow)"
            break
        }
        $iscsiNow = ($st.payload.Status.components | Where-Object { $_.kind -eq "Iscsi" }).detail
        if ($iscsiNow -match "sess=(\d+)" -and [int]$Matches[1] -gt 0) {
            $detected = $true
            $detectReason = "iSCSI session active ($iscsiNow)"
            break
        }
    } catch {}

    if (Test-Path $logFile) {
        $tail = Get-Content $logFile -Tail 20
        $newHit = $tail | Where-Object { $_ -match "LOGIN|DHCP ACK|TFTP.*complete|boot\.wim" } | Select-Object -Last 1
        if ($newHit -and (Get-Content $logFile).Count -gt $baseLogCount) {
            $detected = $true
            $detectReason = "log activity: $newHit"
            break
        }
    }
}

if (-not $detected) {
    Write-Host "[FAIL] Step 2 - No client detected within $TimeoutSeconds s." -ForegroundColor Red
    Write-Host "`nTriage suggestions (see docs/deployment-runbook.md section 4):" -ForegroundColor Yellow
    Write-Host "  1. Check client BIOS: UEFI mode, Secure Boot ON, PXE IPv4 first."
    Write-Host "  2. Verify DHCP Option 66/67 and firewall rules (UDP 67/69, TCP 8080/3260)."
    Write-Host "  3. Confirm client NIC PCI ID is INJECTED in WinPE (drivers/nic/manifest.json)."
    Write-Host "  4. Confirm active master .raw image is set in Console -> Images -> Set Active."
    Write-Host "  5. Inspect tail of $logFile."
    exit 1
}

Write-Host "[PASS] Step 2 - Client detected ($detectReason)" -ForegroundColor Green

# Step 4: Check write-back activity
$wbNow = [int64](Get-WbActivityCount)
$wbStats = (Invoke-ArwanIpc "GetWritebackStats").payload.WritebackStats
if ($wbNow -gt $baseWbBytes -or $wbStats.active_volumes -gt 0 -or $wbStats.ram_bytes_used -gt 0) {
    Write-Host "[PASS] Step 3 - Write-back activity detected (active_vol=$($wbStats.active_volumes), ram=$($wbStats.ram_bytes_used)B, ssd_delta=$($wbNow - $baseWbBytes)B)" -ForegroundColor Green
} else {
    Write-Host "[WARN] Step 3 - No write-back delta observed yet (client may still be in early PXE/WinPE phase)." -ForegroundColor Yellow
}

# Step 5: Stability check (60 seconds, check for error lines or reconnect loops)
Write-Host "`nWaiting $StabilitySeconds s to verify stability..." -ForegroundColor Cyan
$preStableLogCount = if (Test-Path $logFile) { (Get-Content $logFile).Count } else { 0 }
Start-Sleep -Seconds $StabilitySeconds
$newErrors = @()
if (Test-Path $logFile) {
    $allLines = Get-Content $logFile
    if ($allLines.Count -gt $preStableLogCount) {
        $slice = $allLines[$preStableLogCount..($allLines.Count - 1)]
        $newErrors = @($slice | Where-Object { $_ -match "\[ERROR\]|\[CRITICAL\]" })
    }
}

if ($newErrors.Count -eq 0) {
    Write-Host "[PASS] Step 4 - Stability check passed ($StabilitySeconds s, 0 new ERROR/CRITICAL log lines)." -ForegroundColor Green
    exit 0
} else {
    Write-Host "[FAIL] Step 4 - $($newErrors.Count) new error(s) logged during stability window:" -ForegroundColor Red
    $newErrors | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
    exit 1
}
