#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$ServerIp = "127.0.0.1",
    [int]$HttpPort = 8080,
    [int]$DhcpPort = 67,
    [int]$TftpPort = 69,
    [int]$IscsiPort = 3260,
    [int]$ClientCount = 60,
    [string]$ReportPath = "C:\ArwanBuild\output\benchmark-report.md"
)

$ErrorActionPreference = "Stop"

function Invoke-ArwanIpc([string]$JsonCmd) {
    $tok = (Get-Content "C:\ProgramData\ArwanDiskless\ipc.token").Trim()
    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', 'arwan-diskless', [System.IO.Pipes.PipeDirection]::InOut)
    $pipe.Connect(3000)
    $sw = New-Object System.IO.StreamWriter($pipe); $sw.AutoFlush = $true
    $sr = New-Object System.IO.StreamReader($pipe)
    $sw.WriteLine("{`"token`":`"$tok`",`"command`":$JsonCmd}")
    $resp = $sr.ReadLine()
    $pipe.Dispose()
    $resp | ConvertFrom-Json
}

function Run-ParallelBenchmark([string]$Name, [int]$Count, [scriptblock]$Worker, [hashtable]$SharedArgs) {
    $pool = [runspacefactory]::CreateRunspacePool(1, [Math]::Max($Count, 1))
    $pool.Open()
    $jobs = New-Object System.Collections.Generic.List[object]
    $totalSw = [System.Diagnostics.Stopwatch]::StartNew()

    for ($i = 0; $i -lt $Count; $i++) {
        $ps = [powershell]::Create()
        $ps.RunspacePool = $pool
        [void]$ps.AddScript($Worker).AddArgument($i).AddArgument($SharedArgs)
        $handle = $ps.BeginInvoke()
        $jobs.Add([PSCustomObject]@{ PS = $ps; Handle = $handle })
    }

    $latencies = New-Object System.Collections.Generic.List[double]
    $bytesTotal = 0L
    $ok = 0
    $fail = 0
    $errors = New-Object System.Collections.Generic.List[string]

    foreach ($j in $jobs) {
        try {
            $res = $j.PS.EndInvoke($j.Handle)
            if ($res -and $res.Ok) {
                $ok++
                $latencies.Add([double]$res.Ms)
                $bytesTotal += [long]$res.Bytes
            } else {
                $fail++
                if ($res -and $res.Error) { $errors.Add([string]$res.Error) }
            }
        } catch {
            $fail++
            $errors.Add($_.Exception.Message)
        } finally {
            $j.PS.Dispose()
        }
    }
    $totalSw.Stop()
    $pool.Close()
    $pool.Dispose()

    $minMs = if ($latencies.Count -gt 0) { [math]::Round(($latencies | Measure-Object -Minimum).Minimum, 2) } else { 0 }
    $avgMs = if ($latencies.Count -gt 0) { [math]::Round(($latencies | Measure-Object -Average).Average, 2) } else { 0 }
    $maxMs = if ($latencies.Count -gt 0) { [math]::Round(($latencies | Measure-Object -Maximum).Maximum, 2) } else { 0 }
    $wallMs = [math]::Round($totalSw.Elapsed.TotalMilliseconds, 2)
    $mbps = if ($totalSw.Elapsed.TotalSeconds -gt 0) {
        [math]::Round((($bytesTotal / 1MB) / $totalSw.Elapsed.TotalSeconds), 2)
    } else { 0 }

    [PSCustomObject]@{
        Name       = $Name
        Clients    = $Count
        Ok         = $ok
        Fail       = $fail
        WallMs     = $wallMs
        MinMs      = $minMs
        AvgMs      = $avgMs
        MaxMs      = $maxMs
        BytesMB    = [math]::Round($bytesTotal / 1MB, 2)
        Throughput = $mbps
        SampleErr  = if ($errors.Count -gt 0) { $errors[0] } else { "" }
    }
}

$dhcpWorker = {
    param($idx, $cfg)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $udp = New-Object System.Net.Sockets.UdpClient(0)
        $udp.Client.ReceiveTimeout = 5000
        $list = New-Object 'System.Collections.Generic.List[byte]'
        $hdr = New-Object byte[] 240
        $hdr[0] = 1; $hdr[1] = 1; $hdr[2] = 6
        $hdr[4] = [byte](($idx -shr 8) -band 0xFF); $hdr[5] = [byte]($idx -band 0xFF)
        $hdr[10] = 0x80
        $hdr[28] = 0xDE; $hdr[29] = 0xAD; $hdr[30] = 0xBE; $hdr[31] = 0xEF; $hdr[32] = 0x01; $hdr[33] = [byte]($idx -band 0xFF)
        $hdr[236] = 0x63; $hdr[237] = 0x82; $hdr[238] = 0x53; $hdr[239] = 0x63
        $list.AddRange($hdr)
        $list.AddRange([byte[]](53, 1, 1))
        $vc = [System.Text.Encoding]::ASCII.GetBytes("PXEClient:Arch:00007:UNDI:003016")
        $list.Add(60); $list.Add([byte]$vc.Length); $list.AddRange($vc)
        $list.AddRange([byte[]](93, 2, 0, 7))
        $list.Add(255)
        $b = $list.ToArray()
        [void]$udp.Send($b, $b.Length, $cfg.ServerIp, $cfg.DhcpPort)
        $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
        $r = $udp.Receive([ref]$ep)
        $udp.Close()
        $sw.Stop()
        [PSCustomObject]@{ Ok = ($r.Length -ge 240 -and $r[0] -eq 2); Ms = $sw.Elapsed.TotalMilliseconds; Bytes = $r.Length; Error = "" }
    } catch {
        $sw.Stop()
        [PSCustomObject]@{ Ok = $false; Ms = $sw.Elapsed.TotalMilliseconds; Bytes = 0; Error = $_.Exception.Message }
    }
}

$tftpWorker = {
    param($idx, $cfg)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $udp = New-Object System.Net.Sockets.UdpClient(0)
        $udp.Client.ReceiveTimeout = 8000
        $rrq = New-Object 'System.Collections.Generic.List[byte]'
        $rrq.AddRange([byte[]](0, 1))
        $rrq.AddRange([System.Text.Encoding]::ASCII.GetBytes("arwan-pxe-test.bin")); $rrq.Add(0)
        $rrq.AddRange([System.Text.Encoding]::ASCII.GetBytes("octet")); $rrq.Add(0)
        $rrq.AddRange([System.Text.Encoding]::ASCII.GetBytes("blksize")); $rrq.Add(0)
        $rrq.AddRange([System.Text.Encoding]::ASCII.GetBytes("1468")); $rrq.Add(0)
        $rb = $rrq.ToArray()
        [void]$udp.Send($rb, $rb.Length, $cfg.ServerIp, $cfg.TftpPort)
        $total = 0L
        $blksize = 1468
        while ($true) {
            $ep = New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any, 0)
            $d = $udp.Receive([ref]$ep)
            $op = ([int]$d[0] -shl 8) -bor $d[1]
            if ($op -eq 6) {
                [void]$udp.Send([byte[]](0, 4, 0, 0), 4, $ep)
            } elseif ($op -eq 3) {
                $len = $d.Length - 4
                $total += $len
                [void]$udp.Send([byte[]](0, 4, $d[2], $d[3]), 4, $ep)
                if ($len -lt $blksize) { break }
            } else {
                throw "Unexpected TFTP opcode $op"
            }
        }
        $udp.Close()
        $sw.Stop()
        [PSCustomObject]@{ Ok = ($total -eq 65536); Ms = $sw.Elapsed.TotalMilliseconds; Bytes = $total; Error = "" }
    } catch {
        $sw.Stop()
        [PSCustomObject]@{ Ok = $false; Ms = $sw.Elapsed.TotalMilliseconds; Bytes = 0; Error = $_.Exception.Message }
    }
}

$httpWorker = {
    param($idx, $cfg)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $wc = New-Object System.Net.WebClient
        $data = $wc.DownloadData("http://$($cfg.ServerIp):$($cfg.HttpPort)/files/arwan-http-test.bin")
        $wc.Dispose()
        $sw.Stop()
        [PSCustomObject]@{ Ok = ($data.Length -eq 1048576); Ms = $sw.Elapsed.TotalMilliseconds; Bytes = $data.Length; Error = "" }
    } catch {
        $sw.Stop()
        [PSCustomObject]@{ Ok = $false; Ms = $sw.Elapsed.TotalMilliseconds; Bytes = 0; Error = $_.Exception.Message }
    }
}

$iscsiWorker = {
    param($idx, $cfg)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $tcp = New-Object System.Net.Sockets.TcpClient
        $tcp.ReceiveTimeout = 10000
        $tcp.SendTimeout = 10000
        $tcp.Connect($cfg.ServerIp, $cfg.IscsiPort)
        $ns = $tcp.GetStream()

        function Send-Pdu($ns, [byte[]]$bhs, [byte[]]$data) {
            $dlen = $data.Length
            $bhs[5] = [byte](($dlen -shr 16) -band 0xFF)
            $bhs[6] = [byte](($dlen -shr 8) -band 0xFF)
            $bhs[7] = [byte]($dlen -band 0xFF)
            $ns.Write($bhs, 0, 48)
            if ($dlen -gt 0) {
                $ns.Write($data, 0, $dlen)
                $pad = ((($dlen + 3) -band (-4)) - $dlen)
                if ($pad -gt 0) { $ns.Write((New-Object byte[] $pad), 0, $pad) }
            }
            $ns.Flush()
        }
        function Read-Exact($ns, [int]$n) {
            $buf = New-Object byte[] $n
            $got = 0
            while ($got -lt $n) {
                $r = $ns.Read($buf, $got, $n - $got)
                if ($r -le 0) { throw "EOF reading iSCSI PDU" }
                $got += $r
            }
            ,$buf
        }
        function Read-Pdu($ns) {
            $bhs = Read-Exact $ns 48
            $dlen = ([int]$bhs[5] -shl 16) -bor ([int]$bhs[6] -shl 8) -bor [int]$bhs[7]
            $plen = ($dlen + 3) -band (-4)
            $data = if ($plen -gt 0) { Read-Exact $ns $plen } else { New-Object byte[] 0 }
            [PSCustomObject]@{ Op = ($bhs[0] -band 0x3F); Bhs = $bhs; Data = $data; DataLen = $dlen }
        }

        # 1. Login Direct to FullFeaturePhase
        $kv = "InitiatorName=iqn.2026-12.bench:pc-$idx`0TargetName=iqn.2026-12.local.arwan:target-main`0SessionType=Normal`0HeaderDigest=None`0DataDigest=None`0MaxRecvDataSegmentLength=65536`0"
        $kvBytes = [System.Text.Encoding]::ASCII.GetBytes($kv)
        $bhs = New-Object byte[] 48
        $bhs[0] = 0x43; $bhs[1] = 0x87 # Login + Immediate, T=1 CSG=1 NSG=3
        $bhs[8] = 0x00; $bhs[9] = 0x02; $bhs[10] = 0x3D; $bhs[13] = [byte]($idx -band 0xFF)
        $bhs[19] = 1
        Send-Pdu $ns $bhs $kvBytes
        $resp = Read-Pdu $ns
        if ($resp.Op -ne 0x23 -or $resp.Bhs[36] -ne 0) { throw "iSCSI login failed" }

        # 2. WRITE(10) 4096 bytes to LUN 1
        $wbData = New-Object byte[] 4096
        $wbData[0] = 0xAB; $wbData[1] = [byte]($idx -band 0xFF)
        $wbBhs = New-Object byte[] 48
        $wbBhs[0] = 0x01; $wbBhs[1] = 0xA0; $wbBhs[9] = 1; $wbBhs[19] = 2
        $wbBhs[22] = 0x10; $wbBhs[23] = 0x00 # 4096 bytes
        $wbBhs[32] = 0x2A; $wbBhs[40] = 8 # 8 blocks
        Send-Pdu $ns $wbBhs $wbData
        $wresp = Read-Pdu $ns
        if ($wresp.Op -ne 0x21 -or $wresp.Bhs[3] -ne 0) { throw "LUN 1 write failed" }

        # 3. READ(10) 65536 bytes from LUN 0 (shared master RAM cache!)
        $rdBhs = New-Object byte[] 48
        $rdBhs[0] = 0x01; $rdBhs[1] = 0xC0; $rdBhs[9] = 0; $rdBhs[19] = 3
        $rdBhs[21] = 0x01; $rdBhs[22] = 0x00; $rdBhs[23] = 0x00 # 65536 bytes
        $rdBhs[32] = 0x28; $rdBhs[40] = 128 # 128 blocks
        Send-Pdu $ns $rdBhs (New-Object byte[] 0)
        $rresp = Read-Pdu $ns
        if ($rresp.Op -ne 0x25 -or $rresp.DataLen -ne 65536) { throw "LUN 0 read failed" }

        # 4. Logout
        $loBhs = New-Object byte[] 48
        $loBhs[0] = 0x46; $loBhs[1] = 0x80; $loBhs[19] = 4
        Send-Pdu $ns $loBhs (New-Object byte[] 0)
        $null = Read-Pdu $ns

        $tcp.Close()
        $sw.Stop()
        [PSCustomObject]@{ Ok = $true; Ms = $sw.Elapsed.TotalMilliseconds; Bytes = (65536 + 4096); Error = "" }
    } catch {
        $sw.Stop()
        [PSCustomObject]@{ Ok = $false; Ms = $sw.Elapsed.TotalMilliseconds; Bytes = 0; Error = $_.Exception.Message }
    }
}

$shared = @{
    ServerIp  = $ServerIp
    HttpPort  = $HttpPort
    DhcpPort  = $DhcpPort
    TftpPort  = $TftpPort
    IscsiPort = $IscsiPort
}

Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  Arwan Diskless - Live Benchmark Suite" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "Target: $ServerIp | Concurrent Clients: $ClientCount"

$wbBefore = (Invoke-ArwanIpc '"GetWritebackStats"').payload.WritebackStats
$results = New-Object 'System.Collections.Generic.List[object]'

foreach ($test in @(
    @{ Name = "DHCP PXE (1 client)";          Count = 1;            Script = $dhcpWorker },
    @{ Name = "DHCP PXE ($ClientCount concurrent)"; Count = $ClientCount; Script = $dhcpWorker },
    @{ Name = "TFTP 64KB (1 client)";         Count = 1;            Script = $tftpWorker },
    @{ Name = "TFTP 64KB ($ClientCount concurrent)"; Count = $ClientCount; Script = $tftpWorker },
    @{ Name = "HTTP 1MiB (1 client)";         Count = 1;            Script = $httpWorker },
    @{ Name = "HTTP 1MiB ($ClientCount concurrent)"; Count = $ClientCount; Script = $httpWorker },
    @{ Name = "iSCSI LUN0+1 (1 client)";      Count = 1;            Script = $iscsiWorker },
    @{ Name = "iSCSI LUN0+1 ($ClientCount concurrent)"; Count = $ClientCount; Script = $iscsiWorker }
)) {
    Write-Host "Running: $($test.Name)..." -ForegroundColor Yellow
    $r = Run-ParallelBenchmark -Name $test.Name -Count $test.Count -Worker $test.Script -SharedArgs $shared
    $results.Add($r)
}

Start-Sleep -Seconds 1
$wbAfter = (Invoke-ArwanIpc '"GetWritebackStats"').payload.WritebackStats
$resetsDelta = $wbAfter.resets_total - $wbBefore.resets_total

$results | Format-Table Name, Clients, Ok, Fail, WallMs, MinMs, AvgMs, MaxMs, BytesMB, Throughput -AutoSize

# Build honest Markdown report
$rows = $results | ForEach-Object {
    "| $($_.Name) | $($_.Ok)/$($_.Clients) | $($_.WallMs) ms | $($_.MinMs) / $($_.AvgMs) / $($_.MaxMs) ms | $($_.BytesMB) MB | $($_.Throughput) MB/s |"
}
$timestamp = Get-Date -Format "yyyy-MM-dd HH:mm:ss"
$report = @"
# Arwan Diskless — Laporan Benchmark Jujur

Tanggal: **$timestamp**  
Target uji: **$ServerIp** (loopback lokal pada server — **bukan** cold boot jaringan LAN fisik 60 PC)

## 1. Hasil Pengukuran Langsung (Live Service)

| Pengujian | Sukses | Wall Time | Min / Avg / Max | Total Data | Throughput Agregat |
|---|---|---|---|---|---|
$($rows -join "`n")

## 2. Verifikasi Write-back Volatil & Master Read Cache

- Active volumes sebelum → sesudah: **$($wbBefore.active_volumes) → $($wbAfter.active_volumes)**
- RAM write-back tersisa setelah disconnect: **$($wbAfter.ram_bytes_used) bytes**
- SSD write-back spill tersisa setelah disconnect: **$($wbAfter.ssd_bytes_used) bytes**
- Total reset write-back selama benchmark: **+$resetsDelta** (diharapkan ``+$($ClientCount + 1)``)
- Master RAM Cache hit / miss sesudah uji: **$($wbAfter.master_cache_hits) / $($wbAfter.master_cache_misses)**

## 3. Analisis Jujur Target Cold-Boot 30 Detik (60 Client Serentak)

> **PERINGATAN JUJUR:** Angka di atas mengukur layanan protokol pada **loopback lokal** (payload uji 64 KB TFTP, 1 MiB HTTP, 64 KB LUN 0 + 4 KB LUN 1 iSCSI). Ini **BUKAN** bukti bahwa 60 PC fisik cold boot Windows 11 mencapai 30 detik.

Estimasi batas fisik jaringan untuk **60 client serentak** dengan ``boot.wim`` ~500 MB + baca boot Windows 11 ~2,5 GB/client (= **~180 GB total**):

| Kecepatan Uplink Server | Kapasitas Teoretis | Estimasi Waktu Transfer Murni (180 GB) | Kemungkinan <= 30 Detik? |
|---|---|---|---|
| **1 Gbps** (~115 MB/s) | 115 MB/s | ~1.602 detik (~26,7 menit) | **TIDAK MUNGKIN** |
| **10 Gbps** (~1.150 MB/s) | 1,15 GB/s | ~160 detik (~2,7 menit) | **TIDAK** (kecuali cache client/staggered boot) |
| **25 Gbps** (~2.800 MB/s) | 2,8 GB/s | ~66 detik | **BELUM** |
| **40 Gbps** (~4.500 MB/s) | 4,5 GB/s | ~41 detik | **Mendekati** (butuh NVMe RAID + RAM cache besar) |
| **100 Gbps** (~11.000 MB/s) | 11 GB/s | ~17 detik (transfer saja) | **Secara fisik memungkinkan** + overhead BIOS/UEFI/OS |

### Bottleneck Utama di Dunia Nyata
1. **Uplink server & switch** (untuk 60 client serentak, 10 Gbps tidak cukup secara fisik untuk 180 GB dalam 30 detik).
2. **NIC client** (1 Gbps membatasi tiap client maksimal ~115 MB/s).
3. **Random read IOPS NVMe** jika Master RAM Read Cache kurang besar (rekomendasi >= 32–64 GB RAM server khusus cache master image + NVMe khusus Write-back).
4. **TFTP** lambat untuk file besar — selalu gunakan **HTTP Boot** untuk ``boot.wim``.

## 4. Status Uji Vanguard & Hardware Fisik

- **Belum diuji** pada client fisik Windows 11 (membutuhkan PC client UEFI + Secure Boot + TPM 2.0 + HVCI + Vanguard). Lihat ``vanguard-checklist.md``.
"@

$reportDir = Split-Path -Parent $ReportPath
if (-not (Test-Path $reportDir)) { New-Item -ItemType Directory -Path $reportDir -Force | Out-Null }
Set-Content -Path $ReportPath -Value $report -Encoding UTF8
Write-Host "`nLaporan benchmark tersimpan di: $ReportPath" -ForegroundColor Green
