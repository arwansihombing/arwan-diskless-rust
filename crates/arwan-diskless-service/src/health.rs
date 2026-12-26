//! Live server hardware health telemetry (CPU, RAM, disks, roles, SMART, thermal zones, voltage probes).

use arwan_shared::{
    extract_drive_prefix, validate_storage_layout, DiskHealthInfo, ServerConfig,
    ServerHealthSnapshot, VoltageProbeInfo,
};
use chrono::Local;
use serde::Deserialize;
use std::collections::HashMap;
use std::process::Command;
use sysinfo::{Components, Disks, System};

#[derive(Debug, Default, Deserialize)]
struct PsDiskHealth {
    #[serde(rename = "DriveLetter")]
    drive_letter: Option<String>,
    #[serde(rename = "MediaType")]
    media_type: Option<String>,
    #[serde(rename = "BusType")]
    bus_type: Option<String>,
    #[serde(rename = "HealthStatus")]
    health_status: Option<String>,
    #[serde(rename = "VolumeHealthStatus")]
    volume_health_status: Option<String>,
    #[serde(rename = "Temperature")]
    temperature: Option<i32>,
    #[serde(rename = "Wear")]
    wear: Option<u32>,
    #[serde(rename = "ReadErrorsTotal")]
    read_errors: Option<u64>,
    #[serde(rename = "WriteErrorsTotal")]
    write_errors: Option<u64>,
    #[serde(rename = "PowerOnHours")]
    power_on_hours: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct PsVoltageProbe {
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "CurrentReading")]
    current_reading: Option<i32>,
    #[serde(rename = "Status")]
    status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PsThermalZone {
    #[serde(rename = "InstanceName")]
    instance_name: Option<String>,
    #[serde(rename = "TempC")]
    temp_c: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct PsHwBundle {
    #[serde(default)]
    disks: Vec<PsDiskHealth>,
    #[serde(default)]
    voltages: Vec<PsVoltageProbe>,
    #[serde(default)]
    thermals: Vec<PsThermalZone>,
}

fn query_windows_hw_bundle() -> PsHwBundle {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$diskRows = @()
$volMap = @{}
$volHealth = @{}
foreach ($p in Get-Partition | Where-Object { $_.DriveLetter }) {
    $volMap[[string]$p.DiskNumber] = "$($p.DriveLetter):"
}
foreach ($v in Get-Volume | Where-Object { $_.DriveLetter }) {
    $volHealth["$($v.DriveLetter):"] = [string]$v.HealthStatus
}
foreach ($pd in Get-PhysicalDisk) {
    $dl = $volMap[[string]$pd.DeviceId]
    $rc = $pd | Get-StorageReliabilityCounter
    $diskRows += [PSCustomObject]@{
        DriveLetter = $dl
        MediaType = [string]$pd.MediaType
        BusType = [string]$pd.BusType
        HealthStatus = [string]$pd.HealthStatus
        VolumeHealthStatus = if ($dl -and $volHealth.ContainsKey($dl)) { $volHealth[$dl] } else { "Unknown" }
        Temperature = if ($rc -and $null -ne $rc.Temperature) { [int]$rc.Temperature } else { $null }
        Wear = if ($rc -and $null -ne $rc.Wear) { [int]$rc.Wear } else { $null }
        ReadErrorsTotal = if ($rc -and $null -ne $rc.ReadErrorsTotal) { [int64]$rc.ReadErrorsTotal } else { $null }
        WriteErrorsTotal = if ($rc -and $null -ne $rc.WriteErrorsTotal) { [int64]$rc.WriteErrorsTotal } else { $null }
        PowerOnHours = if ($rc -and $null -ne $rc.PowerOnHours) { [int64]$rc.PowerOnHours } else { $null }
    }
}
$volts = @(Get-CimInstance -Namespace root/cimv2 -ClassName Win32_VoltageProbe | ForEach-Object {
    [PSCustomObject]@{
        Name = [string]$_.Name
        CurrentReading = if ($null -ne $_.CurrentReading) { [int]$_.CurrentReading } else { $null }
        Status = [string]$_.Status
    }
})
$therms = @(Get-CimInstance -Namespace root/wmi -ClassName MSAcpi_ThermalZoneTemperature | ForEach-Object {
    [PSCustomObject]@{
        InstanceName = [string]$_.InstanceName
        TempC = [math]::Round(($_.CurrentTemperature / 10.0) - 273.15, 1)
    }
})
[PSCustomObject]@{
    disks = $diskRows
    voltages = $volts
    thermals = $therms
} | ConvertTo-Json -Depth 4 -Compress
"#;

    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output();

    let Ok(output) = out else {
        return PsHwBundle::default();
    };
    if !output.status.success() {
        return PsHwBundle::default();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<PsHwBundle>(text.trim()).unwrap_or_default()
}

fn determine_disk_role(drv_prefix: &str, cfg: &ServerConfig) -> (String, bool) {
    let mut roles = Vec::new();
    let mut is_wb = false;

    if extract_drive_prefix(&cfg.images_dir).as_deref() == Some(drv_prefix) {
        roles.push("Master Image SSD".to_string());
    }
    if extract_drive_prefix(&cfg.writeback_dir).as_deref() == Some(drv_prefix) {
        roles.push("Write-back SSD".to_string());
        is_wb = true;
    }
    if extract_drive_prefix(&cfg.shared_folder_dir).as_deref() == Some(drv_prefix) {
        roles.push("Shared Folder".to_string());
    }
    for gd in &cfg.game_disks {
        if gd.enabled && extract_drive_prefix(&gd.path).as_deref() == Some(drv_prefix) {
            roles.push(format!("Game Disk '{}' (LUN {})", gd.label, gd.lun));
        }
    }
    if roles.is_empty() {
        if drv_prefix == "C:" {
            roles.push("OS Server".to_string());
        } else {
            roles.push("Belum Ditugaskan".to_string());
        }
    }
    (roles.join(" + "), is_wb)
}

pub fn collect_server_health(cfg: &ServerConfig) -> ServerHealthSnapshot {
    let (cpu_brand, cpu_cores, cpu_usage_percent, ram_total_mb, ram_used_mb, ram_available_mb, process_count) =
        match System::new_all() {
            Ok(mut sys) => {
                sys.refresh_cpu_usage();
                sys.refresh_memory();
                sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
                let brand = sys
                    .cpus()
                    .first()
                    .map(|c| c.brand().to_string())
                    .unwrap_or_else(|| "Unknown CPU".to_string());
                (
                    brand,
                    sys.cpus().len(),
                    sys.global_cpu_usage(),
                    sys.total_memory() / (1024 * 1024),
                    sys.used_memory() / (1024 * 1024),
                    sys.available_memory() / (1024 * 1024),
                    sys.processes().len(),
                )
            }
            Err(e) => (
                format!("Gagal membaca CPU ({})", e),
                0,
                0.0,
                0,
                0,
                0,
                0,
            ),
        };

    let ram_used_percent = if ram_total_mb > 0 {
        (ram_used_mb as f64 / ram_total_mb as f64) * 100.0
    } else {
        0.0
    };

    let hw = query_windows_hw_bundle();
    let mut smart_by_drive: HashMap<String, PsDiskHealth> = HashMap::new();
    for row in hw.disks {
        if let Some(dl) = row.drive_letter.as_ref() {
            smart_by_drive.insert(dl.to_ascii_uppercase(), row);
        }
    }

    let mut disks = Vec::new();
    let mut storage_warnings = validate_storage_layout(cfg);
    if let Ok(disks_info) = Disks::new_with_refreshed_list() {
        for d in &disks_info {
            let mount = d.mount_point().to_string_lossy().to_string();
            let drv = extract_drive_prefix(&mount).unwrap_or_else(|| mount.clone());
            let (role, is_wb) = determine_disk_role(&drv, cfg);

            let total_gb = d.total_space() as f64 / (1024.0 * 1024.0 * 1024.0);
            let available_gb = d.available_space() as f64 / (1024.0 * 1024.0 * 1024.0);
            let used_percent = if total_gb > 0.0 {
                ((total_gb - available_gb) / total_gb) * 100.0
            } else {
                0.0
            };

            let smart = smart_by_drive.get(&drv);
            let media_type = smart
                .and_then(|s| s.media_type.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            let bus_type = smart
                .and_then(|s| s.bus_type.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            let health_status = smart
                .and_then(|s| s.health_status.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            let volume_health_status = smart
                .and_then(|s| s.volume_health_status.clone())
                .unwrap_or_else(|| "Unknown".to_string());
            let temp = smart.and_then(|s| s.temperature);
            let wear = smart.and_then(|s| s.wear);
            let read_err = smart.and_then(|s| s.read_errors);
            let write_err = smart.and_then(|s| s.write_errors);
            let poh = smart.and_then(|s| s.power_on_hours);

            if !volume_health_status.eq_ignore_ascii_case("Healthy")
                && !volume_health_status.eq_ignore_ascii_case("Unknown")
            {
                storage_warnings.push(format!(
                    "PERINGATAN KESEHATAN VOLUME: {} ({}) berstatus '{}' pada Get-Volume — segera jalankan chkdsk / periksa disk!",
                    drv, role, volume_health_status
                ));
            }

            let smart_status = if bus_type.eq_ignore_ascii_case("RAID") {
                format!(
                    "Disk={} Vol={} (Bus RAID: nilai SMART/wear mungkin disembunyikan controller)",
                    health_status, volume_health_status
                )
            } else {
                format!(
                    "Disk={} Vol={} (temp={:?}C wear={:?}% errR={:?} errW={:?})",
                    health_status, volume_health_status, temp, wear, read_err, write_err
                )
            };

            disks.push(DiskHealthInfo {
                name: d.name().to_string_lossy().to_string(),
                mount_point: mount,
                file_system: d.file_system().to_string_lossy().to_string(),
                total_gb: (total_gb * 100.0).round() / 100.0,
                available_gb: (available_gb * 100.0).round() / 100.0,
                used_percent: (used_percent * 10.0).round() / 10.0,
                role,
                is_writeback_disk: is_wb,
                media_type,
                bus_type,
                health_status,
                volume_health_status,
                temperature_c: temp,
                wear_percent: wear,
                read_errors: read_err,
                write_errors: write_err,
                power_on_hours: poh,
                smart_status,
            });
        }
    }

    let thermal_zones: Vec<String> = hw
        .thermals
        .into_iter()
        .filter_map(|t| {
            let name = t.instance_name?;
            let c = t.temp_c?;
            Some(format!("{}: {:.1} C", name, c))
        })
        .collect();

    let voltage_probes: Vec<VoltageProbeInfo> = hw
        .voltages
        .into_iter()
        .map(|v| VoltageProbeInfo {
            name: v.name.unwrap_or_else(|| "Voltage Probe".to_string()),
            reading_mv: v.current_reading,
            status: v.status.unwrap_or_else(|| "Unknown".to_string()),
        })
        .collect();

    let mut sensors = Vec::new();
    if let Ok(components) = Components::new_with_refreshed_list() {
        for c in &components {
            if let Some(temp) = c.temperature() {
                sensors.push(format!("{}: {:.1} C", c.label(), temp));
            }
        }
    }

    let has_mv = voltage_probes.iter().any(|p| p.reading_mv.is_some());
    let voltage_status = if has_mv {
        "Pembacaan tegangan mV aktif dari CIM Win32_VoltageProbe.".to_string()
    } else if !voltage_probes.is_empty() {
        format!(
            "{} probe tegangan terdeteksi (Status OK), namun nilai mV tidak diekspos motherboard melalui Windows standar. Gunakan IPMI/BMC, UPS SNMP/USB, atau helper SuperIO.",
            voltage_probes.len()
        )
    } else {
        "Sensor tegangan mV tidak diekspos oleh Windows standar (butuh IPMI/BMC server atau SuperIO).".to_string()
    };

    ServerHealthSnapshot {
        collected_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        hostname: System::host_name().unwrap_or_else(|_| "unknown".to_string()),
        os_name: System::long_os_version().unwrap_or_else(|_| "Windows".to_string()),
        cpu_brand,
        cpu_cores,
        cpu_usage_percent,
        ram_total_mb,
        ram_used_mb,
        ram_available_mb,
        ram_used_percent: (ram_used_percent * 10.0).round() / 10.0,
        process_count,
        disks,
        thermal_zones,
        voltage_probes,
        sensors,
        voltage_status,
        storage_warnings,
    }
}
