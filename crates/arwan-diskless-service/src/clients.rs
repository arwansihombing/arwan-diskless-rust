//! Persistent Client Registry, Bulk Add, Image/Restore Point Assignment,
//! Wake-on-LAN sender, and Playnite game telemetry event store.

use crate::logger;
use arwan_shared::{
    BulkAddRequest, ClientRecord, GameTelemetryEvent, ImageInfo, RestorePointInfo, CLIENTS_FILE,
    IMAGES_FILE,
};
use chrono::Local;
use std::fs;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::Path;

pub struct RegistryStore {
    pub clients: Vec<ClientRecord>,
    pub images: Vec<ImageInfo>,
    pub game_events: Vec<GameTelemetryEvent>,
}

impl RegistryStore {
    pub fn load_or_init() -> Self {
        let _ = logger::ensure_data_dir();

        let clients = if Path::new(CLIENTS_FILE).exists() {
            fs::read_to_string(CLIENTS_FILE)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<ClientRecord>>(&s).ok())
                .unwrap_or_default()
        } else {
            let empty = Vec::new();
            let _ = save_json(CLIENTS_FILE, &empty);
            empty
        };

        let images = if Path::new(IMAGES_FILE).exists() {
            fs::read_to_string(IMAGES_FILE)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<ImageInfo>>(&s).ok())
                .unwrap_or_else(default_images)
        } else {
            let def = default_images();
            let _ = save_json(IMAGES_FILE, &def);
            def
        };

        Self {
            clients,
            images,
            game_events: Vec::new(),
        }
    }

    pub fn save_clients(&self) -> Result<(), String> {
        save_json(CLIENTS_FILE, &self.clients)
    }

    pub fn save_images(&self) -> Result<(), String> {
        save_json(IMAGES_FILE, &self.images)
    }

    /// Sets `image_id` as the single active master image (mutually exclusive) and persists to `IMAGES_FILE`.
    pub fn set_active_image(&mut self, image_id: &str) -> Result<Vec<ImageInfo>, String> {
        set_active_image_in_slice(&mut self.images, image_id)?;
        self.save_images()?;
        Ok(self.images.clone())
    }

    pub fn register_uploaded_image(
        &mut self,
        image_id: &str,
        name: &str,
        file_path: &str,
        size_bytes: u64,
    ) -> Result<(), String> {
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        if let Some(existing) = self.images.iter_mut().find(|i| i.id == image_id) {
            existing.name = name.to_string();
            existing.file_path = file_path.to_string();
            existing.size_bytes = size_bytes;
            existing.published_at = now.clone();
        } else {
            let lower = name.to_ascii_lowercase();
            let os_family = if lower.contains("win10") || lower.contains("windows 10") {
                "Windows 10".to_string()
            } else {
                "Windows 11".to_string()
            };
            self.images.push(ImageInfo {
                id: image_id.to_string(),
                name: name.to_string(),
                file_path: file_path.to_string(),
                size_bytes,
                active: false,
                published_at: now.clone(),
                os_family,
                restore_points: vec![RestorePointInfo {
                    id: "rp-base".to_string(),
                    label: "Base Uploaded Image".to_string(),
                    created_at: now,
                    note: "Di-upload dari PC client melalui Arwan Image Tool".to_string(),
                }],
            });
        }
        self.save_images()
    }

    pub fn add_client(&mut self, mut rec: ClientRecord) -> Result<ClientRecord, String> {
        if rec.id.trim().is_empty() {
            rec.id = format!("pc-{:02}", rec.station_number);
        }
        if self.clients.iter().any(|c| c.id == rec.id) {
            return Err(format!("Client ID '{}' sudah terdaftar", rec.id));
        }
        rec.mac = rec.mac.trim().to_ascii_uppercase();
        self.clients.push(rec.clone());
        self.clients.sort_by_key(|c| c.station_number);
        self.save_clients()?;
        Ok(rec)
    }

    pub fn bulk_add(&mut self, req: BulkAddRequest) -> Result<usize, String> {
        if req.count == 0 || req.count > 500 {
            return Err("Jumlah bulk add harus antara 1 sampai 500".to_string());
        }
        let start_ip: Ipv4Addr = req
            .start_ip
            .parse()
            .map_err(|e| format!("start_ip tidak valid: {}", e))?;
        let base_ip_u32 = u32::from(start_ip);

        let mut added = 0usize;
        for idx in 0..req.count {
            let station = req.start_station + idx;
            let id = format!("pc-{:02}", station);
            if self.clients.iter().any(|c| c.id == id) {
                continue;
            }
            let ip = Ipv4Addr::from(base_ip_u32 + idx);
            let mac = req
                .mac_list
                .get(idx as usize)
                .map(|m| m.trim().to_ascii_uppercase())
                .unwrap_or_default();

            let rec = ClientRecord {
                id,
                station_number: station,
                hostname: format!("{}{:02}", req.hostname_prefix, station),
                mac,
                ip: ip.to_string(),
                group_name: req.group_name.clone(),
                image_id: req.image_id.clone(),
                restore_point_id: req.restore_point_id.clone(),
                pnp_nic_profile: req.pnp_nic_profile.clone(),
                pnp_gpu_profile: req.pnp_gpu_profile.clone(),
                ..Default::default()
            };
            self.clients.push(rec);
            added += 1;
        }
        self.clients.sort_by_key(|c| c.station_number);
        self.save_clients()?;
        Ok(added)
    }

    pub fn update_client(&mut self, updated: ClientRecord) -> Result<(), String> {
        let Some(entry) = self.clients.iter_mut().find(|c| c.id == updated.id) else {
            return Err(format!("Client '{}' tidak ditemukan", updated.id));
        };
        *entry = updated;
        self.clients.sort_by_key(|c| c.station_number);
        self.save_clients()
    }

    pub fn delete_clients(&mut self, ids: &[String]) -> Result<usize, String> {
        let before = self.clients.len();
        self.clients.retain(|c| !ids.contains(&c.id));
        let removed = before - self.clients.len();
        self.save_clients()?;
        Ok(removed)
    }

    pub fn add_restore_point(
        &mut self,
        image_id: &str,
        label: &str,
        note: &str,
    ) -> Result<String, String> {
        let Some(img) = self.images.iter_mut().find(|i| i.id == image_id) else {
            return Err(format!("Image '{}' tidak ditemukan", image_id));
        };
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        let rp_id = format!("rp-{}", Local::now().format("%Y%m%d-%H%M%S"));
        img.restore_points.push(RestorePointInfo {
            id: rp_id.clone(),
            label: label.to_string(),
            created_at: now,
            note: note.to_string(),
        });
        self.save_images()?;
        Ok(rp_id)
    }

    pub fn batch_assign_image(
        &mut self,
        ids: &[String],
        image_id: &str,
        restore_point_id: &str,
    ) -> Result<usize, String> {
        let mut count = 0usize;
        for c in &mut self.clients {
            if ids.contains(&c.id) {
                c.image_id = image_id.to_string();
                c.restore_point_id = restore_point_id.to_string();
                count += 1;
            }
        }
        self.save_clients()?;
        Ok(count)
    }

    pub fn export_csv(&self) -> String {
        let mut out = String::from(
            "id,station_number,hostname,mac,ip,group_name,image_id,restore_point_id,super_mode,pnp_nic_profile,pnp_gpu_profile,audio_volume,display_resolution,disable_task_manager,billing_lock_enabled,shared_folder_enabled\r\n",
        );
        for c in &self.clients {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\r\n",
                c.id,
                c.station_number,
                c.hostname,
                c.mac,
                c.ip,
                c.group_name,
                c.image_id,
                c.restore_point_id,
                c.super_mode,
                c.pnp_nic_profile,
                c.pnp_gpu_profile,
                c.audio_volume,
                c.display_resolution,
                c.disable_task_manager,
                c.billing_lock_enabled,
                c.shared_folder_enabled,
            ));
        }
        out
    }

    pub fn push_game_event(&mut self, mut ev: GameTelemetryEvent) {
        if ev.timestamp.is_empty() {
            ev.timestamp = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
        }
        self.game_events.push(ev);
        if self.game_events.len() > 500 {
            let drain = self.game_events.len() - 500;
            self.game_events.drain(0..drain);
        }
    }
}

fn default_images() -> Vec<ImageInfo> {
    vec![ImageInfo {
        id: "default-master".to_string(),
        name: "Arwan Master Test Image (64 MiB RAW)".to_string(),
        file_path: r"C:\ProgramData\ArwanDiskless\images\arwan-master-test.raw".to_string(),
        size_bytes: 64 * 1024 * 1024,
        active: true,
        published_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        os_family: "Windows 11".to_string(),
        restore_points: vec![RestorePointInfo {
            id: "rp-base".to_string(),
            label: "Base Clean Snapshot".to_string(),
            created_at: Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            note: "Initial test image (bukan Windows 11 OS)".to_string(),
        }],
    }]
}

fn save_json<T: serde::Serialize>(path: &str, value: &T) -> Result<(), String> {
    logger::ensure_data_dir()?;
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| format!("Gagal serialize {}: {}", path, e))?;
    fs::write(path, format!("{}\n", json)).map_err(|e| format!("Gagal menulis {}: {}", path, e))
}

/// Sends a standard Wake-on-LAN UDP magic packet (broadcast port 9) to the given MAC address.
pub fn send_wake_on_lan(mac: &str) -> Result<(), String> {
    let hex_parts: Vec<&str> = mac.split([':', '-', '.']).filter(|s| !s.is_empty()).collect();
    if hex_parts.len() != 6 {
        return Err(format!("Format MAC tidak valid untuk Wake-on-LAN: '{}'", mac));
    }
    let mut mac_bytes = [0u8; 6];
    for (i, part) in hex_parts.iter().enumerate() {
        mac_bytes[i] = u8::from_str_radix(part, 16)
            .map_err(|_| format!("Byte MAC tidak valid: '{}'", part))?;
    }

    let mut magic = [0u8; 102];
    magic[..6].fill(0xFF);
    for i in 0..16 {
        magic[6 + i * 6..12 + i * 6].copy_from_slice(&mac_bytes);
    }

    let sock = UdpSocket::bind("0.0.0.0:0")
        .map_err(|e| format!("Gagal membuat socket WoL: {}", e))?;
    sock.set_broadcast(true)
        .map_err(|e| format!("Gagal set SO_BROADCAST WoL: {}", e))?;
    sock.send_to(&magic, "255.255.255.255:9")
        .map_err(|e| format!("Gagal kirim magic packet WoL: {}", e))?;
    Ok(())
}

pub fn set_active_image_in_slice(images: &mut [ImageInfo], image_id: &str) -> Result<(), String> {
    if !images.iter().any(|img| img.id == image_id) {
        return Err(format!("Image '{}' not found in images.json", image_id));
    }
    for img in images.iter_mut() {
        img.active = img.id == image_id;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_active_image_is_mutually_exclusive_and_persists() {
        let tmp = std::env::temp_dir().join(format!("arwan-images-active-{}.json", std::process::id()));
        let _ = fs::remove_file(&tmp);

        let mut images = vec![
            ImageInfo {
                id: "win11-base".to_string(),
                name: "Windows 11 Base".to_string(),
                file_path: r"G:\images\win11-base.raw".to_string(),
                size_bytes: 60 * 1024 * 1024 * 1024,
                active: true,
                published_at: "2026-12-27 00:00:00".to_string(),
                os_family: "Windows 11".to_string(),
                restore_points: Vec::new(),
            },
            ImageInfo {
                id: "win10-legacy".to_string(),
                name: "Windows 10 Legacy".to_string(),
                file_path: r"G:\images\win10-legacy.raw".to_string(),
                size_bytes: 40 * 1024 * 1024 * 1024,
                active: false,
                published_at: "2026-12-27 00:00:00".to_string(),
                os_family: "Windows 10".to_string(),
                restore_points: Vec::new(),
            },
        ];

        set_active_image_in_slice(&mut images, "win10-legacy").unwrap();
        let json = serde_json::to_string_pretty(&images).unwrap();
        fs::write(&tmp, &json).unwrap();

        let reloaded: Vec<ImageInfo> =
            serde_json::from_str(&fs::read_to_string(&tmp).unwrap()).unwrap();
        assert_eq!(reloaded.iter().filter(|i| i.active).count(), 1);
        assert!(!reloaded[0].active);
        assert!(reloaded[1].active);

        assert!(set_active_image_in_slice(&mut images, "does-not-exist").is_err());
        let _ = fs::remove_file(&tmp);
    }
}
