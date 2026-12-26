//! Loads or initializes `C:\ProgramData\ArwanDiskless\config.json`.

use crate::logger;
use crate::net_detect::{derive_default_pool, DetectedNic};
use arwan_shared::{ServerConfig, CONFIG_FILE};
use std::fs;
use std::path::Path;

pub fn load_or_create_config(detected_nic: Option<&DetectedNic>) -> Result<ServerConfig, String> {
    logger::ensure_data_dir()?;
    let path = Path::new(CONFIG_FILE);

    if path.exists() {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Gagal membaca config {}: {}", CONFIG_FILE, e))?;
        let cfg: ServerConfig = serde_json::from_str(&raw)
            .map_err(|e| format!("Format config {} tidak valid: {}", CONFIG_FILE, e))?;
        return Ok(cfg);
    }

    let mut cfg = ServerConfig::default();
    if let Some(nic) = detected_nic {
        let (start, end, mask, router) = derive_default_pool(nic);
        cfg.dhcp_pool_start = start;
        cfg.dhcp_pool_end = end;
        cfg.dhcp_subnet_mask = mask;
        cfg.dhcp_router = router;
    }

    let json = serde_json::to_string_pretty(&cfg)
        .map_err(|e| format!("Gagal serialize default config: {}", e))?;
    fs::write(path, format!("{}\n", json))
        .map_err(|e| format!("Gagal menulis default config ke {}: {}", CONFIG_FILE, e))?;

    Ok(cfg)
}

pub fn save_config(cfg: &ServerConfig) -> Result<(), String> {
    logger::ensure_data_dir()?;
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Gagal serialize config: {}", e))?;
    fs::write(CONFIG_FILE, format!("{}\n", json))
        .map_err(|e| format!("Gagal menulis config ke {}: {}", CONFIG_FILE, e))
}
