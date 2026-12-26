//! Local driver repository manager: recursive INF parser (UTF-8 & UTF-16LE),
//! PCI VEN/DEV hardware ID extraction, catalog (.cat) check, and local PnP HWID matching.
//!
//! Strictly local — NEVER downloads drivers automatically during boot.

use arwan_shared::{DetectedHardwareDevice, DriverInfInfo};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

/// Ensures `<repo>\nic` and `<repo>\gpu` exist and writes an informational README if absent.
pub fn ensure_driver_repo(repo_dir: &str) -> Result<(), String> {
    let base = Path::new(repo_dir);
    for sub in ["", "nic", "gpu"] {
        let p = if sub.is_empty() {
            base.to_path_buf()
        } else {
            base.join(sub)
        };
        if !p.exists() {
            fs::create_dir_all(&p)
                .map_err(|e| format!("Gagal membuat folder driver {}: {}", p.display(), e))?;
        }
    }

    let readme = base.join("README.txt");
    if !readme.exists() {
        let text = concat!(
            "Arwan Diskless Local Driver Repository\r\n",
            "======================================\r\n",
            "Letakkan driver resmi (INF + SYS + CAT) secara lokal:\r\n",
            "- nic\\  : Driver NIC/LAN (BOOT-CRITICAL — wajib di boot.wim & image Windows 11)\r\n",
            "- gpu\\  : Driver GPU (NON-BOOT-CRITICAL — di-inject sesuai profile hardware client)\r\n",
            "\r\n",
            "TIDAK PERNAH mengunduh driver otomatis saat boot.\r\n"
        );
        let _ = fs::write(readme, text);
    }
    Ok(())
}

/// Decodes INF file bytes supporting UTF-8, UTF-16LE (BOM), and UTF-16BE (BOM).
pub fn decode_inf_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes).to_string()
    }
}

/// Extracts normalized `PCI\VEN_XXXX&DEV_YYYY` tokens from text.
pub fn extract_pci_hwids(text: &str) -> Vec<String> {
    let upper = text.to_ascii_uppercase();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let marker = "PCI\\VEN_";
    let mut pos = 0usize;

    while let Some(rel) = upper[pos..].find(marker) {
        let start = pos + rel;
        let slice = &upper[start..];
        // Minimum format: PCI\VEN_XXXX&DEV_YYYY (21 chars)
        if slice.len() >= 21 {
            let ven = &slice[8..12];
            if &slice[12..17] == "&DEV_" {
                let dev = &slice[17..21];
                if ven.bytes().all(|b| b.is_ascii_hexdigit())
                    && dev.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    let hwid = format!("PCI\\VEN_{}&DEV_{}", ven, dev);
                    if seen.insert(hwid.clone()) {
                        out.push(hwid);
                    }
                }
            }
        }
        pos = start + marker.len();
    }

    out
}

fn parse_inf_file(path: &Path) -> Option<DriverInfInfo> {
    let bytes = fs::read(path).ok()?;
    let text = decode_inf_bytes(&bytes);
    let mut class_name = String::new();
    let mut provider = String::new();
    let mut driver_ver = String::new();

    for raw_line in text.lines() {
        let line = raw_line.split(';').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').to_string();
            match key.as_str() {
                "class" if class_name.is_empty() => class_name = val,
                "provider" if provider.is_empty() => provider = val,
                "driverver" if driver_ver.is_empty() => driver_ver = val,
                _ => {}
            }
        }
    }

    let hardware_ids = extract_pci_hwids(&text);
    let lower_path = path.to_string_lossy().to_ascii_lowercase();
    let category = if class_name.eq_ignore_ascii_case("Net") || lower_path.contains("\\nic\\") {
        "NIC".to_string()
    } else if class_name.eq_ignore_ascii_case("Display") || lower_path.contains("\\gpu\\") {
        "GPU".to_string()
    } else {
        "Other".to_string()
    };
    let boot_critical = category == "NIC";

    // Check if any .cat catalog file exists in the same folder
    let has_catalog_cat = path
        .parent()
        .and_then(|dir| fs::read_dir(dir).ok())
        .map(|entries| {
            entries
                .flatten()
                .any(|e| {
                    e.path()
                        .extension()
                        .and_then(|x| x.to_str())
                        .map(|x| x.eq_ignore_ascii_case("cat"))
                        .unwrap_or(false)
                })
        })
        .unwrap_or(false);

    Some(DriverInfInfo {
        path: path.display().to_string(),
        file_name: path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        category,
        boot_critical,
        provider,
        class_name,
        driver_ver,
        hardware_ids,
        has_catalog_cat,
    })
}

fn scan_dir_recursive(dir: &Path, out: &mut Vec<DriverInfInfo>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            scan_dir_recursive(&p, out);
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("inf"))
            .unwrap_or(false)
        {
            if let Some(info) = parse_inf_file(&p) {
                out.push(info);
            }
        }
    }
}

pub fn scan_driver_repository(repo_dir: &str) -> Vec<DriverInfInfo> {
    let _ = ensure_driver_repo(repo_dir);
    let mut out = Vec::new();
    scan_dir_recursive(Path::new(repo_dir), &mut out);
    out.sort_by(|a, b| a.category.cmp(&b.category).then(a.file_name.cmp(&b.file_name)));
    out
}

#[derive(Debug, Deserialize)]
struct PsPnpDev {
    #[serde(rename = "Class")]
    class_name: Option<String>,
    #[serde(rename = "FriendlyName")]
    friendly_name: Option<String>,
    #[serde(rename = "Status")]
    status: Option<String>,
    #[serde(rename = "InstanceId")]
    instance_id: Option<String>,
}

/// Detects present local NIC and GPU PCI hardware IDs via Windows PnP (`Get-PnpDevice`).
pub fn detect_local_nic_gpu_devices(repo_drivers: &[DriverInfInfo]) -> Vec<DetectedHardwareDevice> {
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$rows = @(Get-PnpDevice -Class Net,Display -PresentOnly | ForEach-Object {
    [PSCustomObject]@{
        Class = [string]$_.Class
        FriendlyName = [string]$_.FriendlyName
        Status = [string]$_.Status
        InstanceId = [string]$_.InstanceId
    }
})
$rows | ConvertTo-Json -Depth 3 -Compress
"#;

    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output();
    let Ok(output) = out else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let devs: Vec<PsPnpDev> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).unwrap_or_default()
    } else {
        serde_json::from_str::<PsPnpDev>(trimmed)
            .map(|one| vec![one])
            .unwrap_or_default()
    };

    devs.into_iter()
        .map(|d| {
            let inst = d.instance_id.unwrap_or_default();
            let pci_hw_id = extract_pci_hwids(&inst)
                .into_iter()
                .next()
                .unwrap_or_else(|| inst.clone());
            let matched_inf = repo_drivers
                .iter()
                .find(|inf| inf.hardware_ids.iter().any(|h| h == &pci_hw_id))
                .map(|inf| inf.file_name.clone());
            DetectedHardwareDevice {
                class_name: d.class_name.unwrap_or_default(),
                friendly_name: d.friendly_name.unwrap_or_default(),
                status: d.status.unwrap_or_default(),
                pci_hw_id,
                matched_inf,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_utf8_and_utf16le_inf_and_match_hwid() {
        let tmp = std::env::temp_dir().join(format!("arwan-drv-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("nic")).unwrap();
        fs::create_dir_all(tmp.join("gpu")).unwrap();

        let nic_inf = "\
[Version]\r\n\
Class=Net\r\n\
Provider=\"Realtek\"\r\n\
DriverVer=10/01/2026,1125.20.1.0\r\n\
[Models]\r\n\
%NIC% = RtlNic, PCI\\VEN_10EC&DEV_8125&SUBSYS_00000000\r\n";
        fs::write(tmp.join("nic").join("rt25cx21x64.inf"), nic_inf).unwrap();
        fs::write(tmp.join("nic").join("rt25cx21x64.cat"), b"cat").unwrap();

        // UTF-16LE with BOM for GPU INF
        let gpu_inf = "\
[Version]\r\n\
Class=Display\r\n\
Provider=\"NVIDIA\"\r\n\
DriverVer=11/10/2026,32.0.15.6614\r\n\
[Models]\r\n\
%GPU% = NvGpu, PCI\\VEN_10DE&DEV_2882\r\n";
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for unit in gpu_inf.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(tmp.join("gpu").join("nv_disp.inf"), utf16).unwrap();

        let found = scan_driver_repository(tmp.to_str().unwrap());
        assert_eq!(found.len(), 2);

        let gpu = found.iter().find(|d| d.category == "GPU").unwrap();
        assert!(!gpu.boot_critical);
        assert_eq!(gpu.provider, "NVIDIA");
        assert!(gpu.hardware_ids.contains(&"PCI\\VEN_10DE&DEV_2882".to_string()));
        assert!(!gpu.has_catalog_cat);

        let nic = found.iter().find(|d| d.category == "NIC").unwrap();
        assert!(nic.boot_critical);
        assert_eq!(nic.provider, "Realtek");
        assert!(nic.hardware_ids.contains(&"PCI\\VEN_10EC&DEV_8125".to_string()));
        assert!(nic.has_catalog_cat);

        let _ = fs::remove_dir_all(&tmp);
    }
}
