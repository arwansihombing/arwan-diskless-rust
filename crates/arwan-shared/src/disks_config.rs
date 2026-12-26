//! Disk role assignment configuration persisted strictly to `config/disks.json`.
//!
//! Development safety: this module only models, validates, and persists JSON state.
//! It NEVER executes `diskpart`, `format`, `chkdsk`, or any destructive disk command.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub const DISKS_CONFIG_REL_PATH: &str = r"config\disks.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskRole {
    Unused,
    MasterImage,
    GameDisk,
    WriteBack,
    SharedFolder,
}

impl Default for DiskRole {
    fn default() -> Self {
        Self::Unused
    }
}

impl DiskRole {
    pub fn display_name(&self) -> &'static str {
        match self {
            DiskRole::Unused => "Unused",
            DiskRole::MasterImage => "Master Image",
            DiskRole::GameDisk => "Game Disk",
            DiskRole::WriteBack => "Write-back",
            DiskRole::SharedFolder => "Shared Folder",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskVolumeEntry {
    pub drive_letter: String, // e.g. "C:", "E:", "F:", "G:"
    pub label: String,
    pub file_system: String,
    pub size_gb: f64,
    pub free_gb: f64,
    pub health_status: String, // "Healthy" | "Warning" | "Unhealthy" | "Unknown"
    pub role: DiskRole,
    /// Used when `role == DiskRole::GameDisk` (must be >= 2; LUN 0=Master, LUN 1=Write-back).
    #[serde(default)]
    pub lun: Option<u16>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisksConfigFile {
    pub schema_version: u32,
    pub dry_run_only: bool,
    pub last_updated: String,
    pub disks: Vec<DiskVolumeEntry>,
}

impl Default for DisksConfigFile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            dry_run_only: true,
            last_updated: String::new(),
            disks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskValidationResult {
    pub valid: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

/// Validates the strict "one role = one physical disk" policy and flags health warnings.
pub fn validate_disk_config(cfg: &DisksConfigFile) -> DiskValidationResult {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let mut role_owners: HashMap<String, Vec<String>> = HashMap::new();
    let mut game_luns: HashMap<u16, String> = HashMap::new();

    for d in &cfg.disks {
        let drv = d.drive_letter.to_ascii_uppercase();

        if d.health_status.eq_ignore_ascii_case("Warning")
            || d.health_status.eq_ignore_ascii_case("Unhealthy")
        {
            warnings.push(format!(
                "Volume {} reports HealthStatus='{}'. Suggested admin check (display only, never auto-run): chkdsk {} /scan",
                drv, d.health_status, drv
            ));
        }

        match d.role {
            DiskRole::Unused => {}
            DiskRole::MasterImage => {
                role_owners.entry("Master Image".to_string()).or_default().push(drv);
            }
            DiskRole::WriteBack => {
                role_owners.entry("Write-back".to_string()).or_default().push(drv);
            }
            DiskRole::SharedFolder => {
                role_owners.entry("Shared Folder".to_string()).or_default().push(drv);
            }
            DiskRole::GameDisk => {
                let lun = d.lun.unwrap_or(2);
                if lun < 2 {
                    errors.push(format!(
                        "Game Disk {} uses LUN {} — Game Disk LUNs must be >= 2 (LUN 0 = Master Image, LUN 1 = Write-back).",
                        drv, lun
                    ));
                } else if let Some(prev) = game_luns.insert(lun, drv.clone()) {
                    errors.push(format!(
                        "Duplicate Game Disk LUN {}: assigned to both {} and {}.",
                        lun, prev, drv
                    ));
                }
            }
        }
    }

    for (role, owners) in &role_owners {
        if owners.len() > 1 {
            errors.push(format!(
                "Role '{}' may only be assigned to one physical disk (currently: {}).",
                role,
                owners.join(", ")
            ));
        }
    }

    // Explicitly warn if Master Image and Write-back share the same physical disk
    if let (Some(masters), Some(wbs)) = (role_owners.get("Master Image"), role_owners.get("Write-back")) {
        for m in masters {
            if wbs.contains(m) {
                warnings.push(format!(
                    "Master Image and Write-back share physical disk {}. Separate them onto dedicated SSDs to avoid I/O contention.",
                    m
                ));
            }
        }
    }

    DiskValidationResult {
        valid: errors.is_empty(),
        errors,
        warnings,
    }
}

/// Returns human-readable recommended production layout guidance.
pub fn recommended_layout_lines() -> Vec<&'static str> {
    vec![
        "Master Image  -> Dedicated SSD (read-only LUN 0; OS master image)",
        "Write-back    -> Dedicated SSD/NVMe (volatile LUN 1 scratch cache; reset every reboot)",
        "Game Disk(s)  -> Dedicated SSD/NVMe per LUN (read-only LUN 2, LUN 3, ...; scale as hardware allows)",
        "Shared Folder -> Separate dedicated disk (SMB share for client data)",
        "OS Server     -> Keep server OS disk separate from client image/write-back roles",
    ]
}

pub fn load_disks_config(path: &Path) -> Result<DisksConfigFile, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
    serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid JSON in {}: {}", path.display(), e))
}

pub fn save_disks_config(path: &Path, cfg: &DisksConfigFile) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize disks.json: {}", e))?;
    fs::write(path, format!("{}\n", json))
        .map_err(|e| format!("Failed to write {}: {}", path.display(), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_duplicate_roles_and_health_warning() {
        let cfg = DisksConfigFile {
            schema_version: 1,
            dry_run_only: true,
            last_updated: "2026-12-27".to_string(),
            disks: vec![
                DiskVolumeEntry {
                    drive_letter: "E:".to_string(),
                    label: "Data".to_string(),
                    file_system: "NTFS".to_string(),
                    size_gb: 1863.0,
                    free_gb: 1400.0,
                    health_status: "Warning".to_string(),
                    role: DiskRole::Unused,
                    lun: None,
                    notes: String::new(),
                },
                DiskVolumeEntry {
                    drive_letter: "F:".to_string(),
                    label: "Game1".to_string(),
                    file_system: "NTFS".to_string(),
                    size_gb: 954.0,
                    free_gb: 143.0,
                    health_status: "Healthy".to_string(),
                    role: DiskRole::GameDisk,
                    lun: Some(2),
                    notes: String::new(),
                },
                DiskVolumeEntry {
                    drive_letter: "G:".to_string(),
                    label: "Game2".to_string(),
                    file_system: "NTFS".to_string(),
                    size_gb: 477.0,
                    free_gb: 270.0,
                    health_status: "Healthy".to_string(),
                    role: DiskRole::GameDisk,
                    lun: Some(2), // duplicate LUN!
                    notes: String::new(),
                },
            ],
        };

        let res = validate_disk_config(&cfg);
        assert!(!res.valid, "duplicate LUN 2 must fail validation");
        assert!(res.errors.iter().any(|e| e.contains("Duplicate Game Disk LUN 2")));
        assert!(res.warnings.iter().any(|w| w.contains("chkdsk E: /scan")));
    }

    #[test]
    fn roundtrip_disks_json_file() {
        let tmp = std::env::temp_dir().join(format!("arwan-disks-cfg-{}.json", std::process::id()));
        let cfg = DisksConfigFile {
            schema_version: 1,
            dry_run_only: true,
            last_updated: "2026-12-27".to_string(),
            disks: vec![DiskVolumeEntry {
                drive_letter: "G:".to_string(),
                label: "Image".to_string(),
                file_system: "NTFS".to_string(),
                size_gb: 476.9,
                free_gb: 270.2,
                health_status: "Healthy".to_string(),
                role: DiskRole::MasterImage,
                lun: None,
                notes: "UI state only".to_string(),
            }],
        };
        save_disks_config(&tmp, &cfg).unwrap();
        let loaded = load_disks_config(&tmp).unwrap();
        assert_eq!(loaded.disks.len(), 1);
        assert_eq!(loaded.disks[0].role, DiskRole::MasterImage);
        let _ = fs::remove_file(&tmp);
    }
}
