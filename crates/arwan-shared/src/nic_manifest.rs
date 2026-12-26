//! Tiered NIC driver manifest loader, PCI ID matcher, and fail-safe WinPE planner.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NicBundleMode {
    /// Tier 1 only, plus auto-promoted Tier 2 entries matching detected client PCI IDs.
    Minimal,
    /// Tier 1, Tier 2, and Tier 3 (maximum motherboard coverage).
    Full,
}

impl Default for NicBundleMode {
    fn default() -> Self {
        Self::Minimal
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NicDriverEntry {
    pub vendor: String,
    pub model: String,
    pub pci_id: Vec<String>,
    pub driver_name: String,
    pub version: String,
    pub tier: u8, // 1 = required, 2 = recommended, 3 = optional/legacy
    pub relative_path: String,
    pub source_url: String,
    pub sha256: String,
    pub win10_ok: bool,
    pub win11_ok: bool,
    #[serde(default)]
    pub approx_size_mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NicManifest {
    pub schema_version: u32,
    pub updated_at: String,
    pub notes: String,
    pub drivers: Vec<NicDriverEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NicMatchItem {
    pub pci_id: String,
    pub status: String, // "injected" | "missing"
    pub driver_name: Option<String>,
    pub relative_path: Option<String>,
    pub tier: Option<u8>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NicInjectionPlan {
    pub mode: NicBundleMode,
    pub can_proceed_boot: bool,
    pub estimated_size_mb: f64,
    pub selected_drivers: Vec<NicDriverEntry>,
    pub per_pci_results: Vec<NicMatchItem>,
}

pub fn normalize_pci_id(raw: &str) -> String {
    let upper = raw.trim().to_ascii_uppercase();
    if let Some(idx) = upper.find("PCI\\VEN_") {
        let slice = &upper[idx..];
        if slice.len() >= 21 && &slice[12..17] == "&DEV_" {
            return slice[..21].to_string();
        }
    }
    upper
}

pub fn load_nic_manifest(path: &Path) -> Result<NicManifest, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read NIC manifest {}: {}", path.display(), e))?;
    serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid NIC manifest JSON {}: {}", path.display(), e))
}

/// Finds the first manifest entry covering `pci_id`.
pub fn find_driver_for_pci_id<'a>(
    manifest: &'a NicManifest,
    pci_id: &str,
) -> Option<&'a NicDriverEntry> {
    let norm = normalize_pci_id(pci_id);
    manifest.drivers.iter().find(|entry| {
        entry
            .pci_id
            .iter()
            .any(|id| normalize_pci_id(id) == norm)
    })
}

/// Builds a fail-safe WinPE NIC injection plan for the specified bundle mode and client PCI IDs.
///
/// Rules:
/// - `Minimal` includes all Tier 1 drivers AND auto-adds any Tier 2/3 driver matching a detected client PCI ID.
/// - `Full` includes all Tier 1, 2, and 3 drivers.
/// - If any requested client PCI ID is NOT found in the manifest, `can_proceed_boot` is `false` (fail-safe).
pub fn build_injection_plan(
    manifest: &NicManifest,
    mode: NicBundleMode,
    client_pci_ids: &[String],
) -> NicInjectionPlan {
    let mut selected_keys = HashSet::new();
    let mut selected_drivers = Vec::new();

    for drv in &manifest.drivers {
        let include = match mode {
            NicBundleMode::Minimal => drv.tier == 1,
            NicBundleMode::Full => drv.tier <= 3,
        };
        if include && selected_keys.insert(drv.relative_path.clone()) {
            selected_drivers.push(drv.clone());
        }
    }

    let mut per_pci_results = Vec::new();
    let mut all_found = true;

    for raw_id in client_pci_ids {
        let norm = normalize_pci_id(raw_id);
        match find_driver_for_pci_id(manifest, &norm) {
            Some(drv) => {
                if selected_keys.insert(drv.relative_path.clone()) {
                    selected_drivers.push(drv.clone());
                }
                per_pci_results.push(NicMatchItem {
                    pci_id: norm,
                    status: "injected".to_string(),
                    driver_name: Some(drv.driver_name.clone()),
                    relative_path: Some(drv.relative_path.clone()),
                    tier: Some(drv.tier),
                    message: format!("Matched {} {} (Tier {})", drv.vendor, drv.model, drv.tier),
                });
            }
            None => {
                all_found = false;
                per_pci_results.push(NicMatchItem {
                    pci_id: norm.clone(),
                    status: "missing".to_string(),
                    driver_name: None,
                    relative_path: None,
                    tier: None,
                    message: format!(
                        "PCI ID {} not found in drivers/nic/manifest.json. Add the official vendor INF/SYS/CAT manually (see docs/nic-driver-management.md) before booting.",
                        norm
                    ),
                });
            }
        }
    }

    let estimated_size_mb: f64 = selected_drivers.iter().map(|d| d.approx_size_mb).sum();

    NicInjectionPlan {
        mode,
        can_proceed_boot: all_found,
        estimated_size_mb: (estimated_size_mb * 10.0).round() / 10.0,
        selected_drivers,
        per_pci_results,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace_manifest_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("drivers")
            .join("nic")
            .join("manifest.json")
    }

    #[test]
    fn manifest_maps_tier1_realtek_and_intel_and_fails_safe_on_unknown() {
        let manifest = load_nic_manifest(&workspace_manifest_path()).expect("manifest must load");
        assert!(manifest.drivers.iter().any(|d| d.tier == 1));
        assert!(manifest.drivers.iter().any(|d| d.tier == 2));
        assert!(manifest.drivers.iter().any(|d| d.tier == 3));

        let rtk = find_driver_for_pci_id(&manifest, "PCI\\VEN_10EC&DEV_8168&SUBSYS_12345678")
            .expect("Realtek RTL8111/8168 must exist in Tier 1");
        assert_eq!(rtk.tier, 1);
        assert!(rtk.win10_ok && rtk.win11_ok);

        let intel = find_driver_for_pci_id(&manifest, "PCI\\VEN_8086&DEV_15B8")
            .expect("Intel I219-V must exist in Tier 1");
        assert_eq!(intel.tier, 1);
        assert!(intel.win10_ok && intel.win11_ok);

        // Minimal mode auto-promotes matching Tier 2 Realtek 2.5G
        let plan_ok = build_injection_plan(
            &manifest,
            NicBundleMode::Minimal,
            &[
                "PCI\\VEN_10EC&DEV_8168".to_string(),
                "PCI\\VEN_8086&DEV_15B8".to_string(),
                "PCI\\VEN_10EC&DEV_8125".to_string(),
            ],
        );
        assert!(plan_ok.can_proceed_boot);
        assert!(plan_ok.selected_drivers.iter().any(|d| d.model.contains("8125")));

        // Unknown PCI ID blocks boot (fail-safe)
        let plan_missing = build_injection_plan(
            &manifest,
            NicBundleMode::Minimal,
            &["PCI\\VEN_FFFF&DEV_9999".to_string()],
        );
        assert!(!plan_missing.can_proceed_boot);
        assert_eq!(plan_missing.per_pci_results[0].status, "missing");
    }
}
