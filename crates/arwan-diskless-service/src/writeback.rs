//! Volatile per-client write-back engine (L1 RAM + L2 dedicated SSD spill)
//! and shared read-only L1 RAM block cache for the Master Image (LUN 0).
//!
//! Guarantee: zero persistence across client disconnect/reboot. When a session ends
//! or resets, both its RAM cache and SSD scratch file are immediately wiped.

use arwan_shared::WritebackStatsSnapshot;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

pub const WB_PAGE_SIZE: usize = 4096;
pub const MASTER_CACHE_BLOCK: usize = 65_536;

#[derive(Default)]
pub struct WritebackMetrics {
    pub active_volumes: AtomicU64,
    pub ram_bytes_used: AtomicU64,
    pub ssd_bytes_used: AtomicU64,
    pub evictions_to_ssd: AtomicU64,
    pub resets_total: AtomicU64,
    pub master_cache_bytes: AtomicU64,
    pub master_cache_hits: AtomicU64,
    pub master_cache_misses: AtomicU64,
}

impl WritebackMetrics {
    pub fn snapshot(&self) -> WritebackStatsSnapshot {
        WritebackStatsSnapshot {
            active_volumes: self.active_volumes.load(Ordering::Relaxed),
            ram_bytes_used: self.ram_bytes_used.load(Ordering::Relaxed),
            ssd_bytes_used: self.ssd_bytes_used.load(Ordering::Relaxed),
            evictions_to_ssd: self.evictions_to_ssd.load(Ordering::Relaxed),
            resets_total: self.resets_total.load(Ordering::Relaxed),
            master_cache_bytes: self.master_cache_bytes.load(Ordering::Relaxed),
            master_cache_hits: self.master_cache_hits.load(Ordering::Relaxed),
            master_cache_misses: self.master_cache_misses.load(Ordering::Relaxed),
        }
    }
}

/// Exclusive lock ensuring at most ONE client can mount Master Image (LUN 0) in Super Mode.
#[derive(Default)]
pub struct SuperModeLock {
    held: AtomicBool,
}

impl SuperModeLock {
    pub fn try_acquire(&self) -> bool {
        self.held
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn release(&self) {
        self.held.store(false, Ordering::SeqCst);
    }
}

/// Per-client volatile write-back volume backed by L1 RAM pages + L2 SSD scratch file.
pub struct VolatileWritebackVolume {
    size_bytes: u64,
    ram_budget_pages: usize,
    ram_pages: HashMap<u64, Box<[u8; WB_PAGE_SIZE]>>,
    ram_order: VecDeque<u64>,
    ssd_pages: HashSet<u64>,
    ssd_path: PathBuf,
    ssd_file: Option<File>,
    metrics: Arc<WritebackMetrics>,
    cleaned: bool,
}

impl VolatileWritebackVolume {
    pub fn new(
        wb_dir: &Path,
        client_tag: &str,
        size_bytes: u64,
        ram_budget_bytes: usize,
        metrics: Arc<WritebackMetrics>,
    ) -> Result<Self, String> {
        fs::create_dir_all(wb_dir)
            .map_err(|e| format!("Gagal membuat folder write-back {}: {}", wb_dir.display(), e))?;
        let safe_tag: String = client_tag
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let ssd_path = wb_dir.join(format!("wb-{}.scratch", safe_tag));
        let _ = fs::remove_file(&ssd_path); // Start strictly clean

        let ram_budget_pages = (ram_budget_bytes / WB_PAGE_SIZE).max(1);
        metrics.active_volumes.fetch_add(1, Ordering::Relaxed);

        Ok(Self {
            size_bytes,
            ram_budget_pages,
            ram_pages: HashMap::new(),
            ram_order: VecDeque::new(),
            ssd_pages: HashSet::new(),
            ssd_path,
            ssd_file: None,
            metrics,
            cleaned: false,
        })
    }

    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    fn ensure_ssd_file(&mut self) -> std::io::Result<&mut File> {
        if self.ssd_file.is_none() {
            let f = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(true)
                .open(&self.ssd_path)?;
            self.ssd_file = Some(f);
        }
        Ok(self.ssd_file.as_mut().unwrap())
    }

    fn evict_one_if_needed(&mut self) -> std::io::Result<()> {
        while self.ram_pages.len() >= self.ram_budget_pages {
            let Some(old_idx) = self.ram_order.pop_front() else {
                break;
            };
            if let Some(page) = self.ram_pages.remove(&old_idx) {
                self.metrics
                    .ram_bytes_used
                    .fetch_sub(WB_PAGE_SIZE as u64, Ordering::Relaxed);
                let offset = old_idx * (WB_PAGE_SIZE as u64);
                let file = self.ensure_ssd_file()?;
                file.seek(SeekFrom::Start(offset))?;
                file.write_all(&*page)?;
                if self.ssd_pages.insert(old_idx) {
                    self.metrics
                        .ssd_bytes_used
                        .fetch_add(WB_PAGE_SIZE as u64, Ordering::Relaxed);
                }
                self.metrics.evictions_to_ssd.fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    fn load_page_copy(&mut self, page_idx: u64) -> std::io::Result<[u8; WB_PAGE_SIZE]> {
        if let Some(p) = self.ram_pages.get(&page_idx) {
            return Ok(**p);
        }
        let mut buf = [0u8; WB_PAGE_SIZE];
        if self.ssd_pages.contains(&page_idx) {
            if let Some(ref mut f) = self.ssd_file {
                let offset = page_idx * (WB_PAGE_SIZE as u64);
                f.seek(SeekFrom::Start(offset))?;
                let _ = f.read_exact(&mut buf);
            }
        }
        Ok(buf)
    }

    pub fn read_range(&mut self, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
        let mut out = vec![0u8; len];
        if offset >= self.size_bytes {
            return Ok(out);
        }
        let max_len = (self.size_bytes - offset).min(len as u64) as usize;
        let mut pos = 0usize;
        while pos < max_len {
            let cur = offset + (pos as u64);
            let page_idx = cur / (WB_PAGE_SIZE as u64);
            let page_off = (cur % (WB_PAGE_SIZE as u64)) as usize;
            let take = (WB_PAGE_SIZE - page_off).min(max_len - pos);

            if let Some(p) = self.ram_pages.get(&page_idx) {
                out[pos..pos + take].copy_from_slice(&p[page_off..page_off + take]);
            } else if self.ssd_pages.contains(&page_idx) {
                if let Some(ref mut f) = self.ssd_file {
                    let foff = page_idx * (WB_PAGE_SIZE as u64) + (page_off as u64);
                    f.seek(SeekFrom::Start(foff))?;
                    f.read_exact(&mut out[pos..pos + take])?;
                }
            }
            // Untouched pages remain zero (already zeroed in `out`)
            pos += take;
        }
        Ok(out)
    }

    pub fn write_range(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        if offset + (data.len() as u64) > self.size_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "Write exceeds volatile write-back capacity",
            ));
        }
        let mut pos = 0usize;
        while pos < data.len() {
            let cur = offset + (pos as u64);
            let page_idx = cur / (WB_PAGE_SIZE as u64);
            let page_off = (cur % (WB_PAGE_SIZE as u64)) as usize;
            let take = (WB_PAGE_SIZE - page_off).min(data.len() - pos);

            if let Some(existing) = self.ram_pages.get_mut(&page_idx) {
                existing[page_off..page_off + take].copy_from_slice(&data[pos..pos + take]);
            } else {
                self.evict_one_if_needed()?;
                let mut page = if take == WB_PAGE_SIZE {
                    [0u8; WB_PAGE_SIZE]
                } else {
                    self.load_page_copy(page_idx)?
                };
                page[page_off..page_off + take].copy_from_slice(&data[pos..pos + take]);
                self.ram_pages.insert(page_idx, Box::new(page));
                self.ram_order.push_back(page_idx);
                self.metrics
                    .ram_bytes_used
                    .fetch_add(WB_PAGE_SIZE as u64, Ordering::Relaxed);
            }
            pos += take;
        }
        Ok(())
    }

    /// Discards ALL volatile writes (both RAM and SSD scratch file).
    pub fn reset(&mut self) {
        let ram_freed = (self.ram_pages.len() * WB_PAGE_SIZE) as u64;
        let ssd_freed = (self.ssd_pages.len() * WB_PAGE_SIZE) as u64;
        self.ram_pages.clear();
        self.ram_order.clear();
        self.ssd_pages.clear();
        self.ssd_file = None;
        let _ = fs::remove_file(&self.ssd_path);

        if ram_freed > 0 {
            self.metrics.ram_bytes_used.fetch_sub(ram_freed, Ordering::Relaxed);
        }
        if ssd_freed > 0 {
            self.metrics.ssd_bytes_used.fetch_sub(ssd_freed, Ordering::Relaxed);
        }
        self.metrics.resets_total.fetch_add(1, Ordering::Relaxed);
    }

    fn destroy(&mut self) {
        if !self.cleaned {
            self.cleaned = true;
            self.reset();
            self.metrics.active_volumes.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for VolatileWritebackVolume {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Shared read-only RAM block cache for the Master Image (LUN 0) across all 60 clients.
pub struct MasterReadCache {
    max_blocks: usize,
    blocks: HashMap<u64, Arc<[u8]>>,
    order: VecDeque<u64>,
    metrics: Arc<WritebackMetrics>,
}

impl MasterReadCache {
    pub fn new(budget_bytes: usize, metrics: Arc<WritebackMetrics>) -> Self {
        let max_blocks = (budget_bytes / MASTER_CACHE_BLOCK).max(16);
        Self {
            max_blocks,
            blocks: HashMap::new(),
            order: VecDeque::new(),
            metrics,
        }
    }

    pub fn get(&self, block_idx: u64) -> Option<Arc<[u8]>> {
        if let Some(b) = self.blocks.get(&block_idx) {
            self.metrics.master_cache_hits.fetch_add(1, Ordering::Relaxed);
            Some(Arc::clone(b))
        } else {
            self.metrics.master_cache_misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    pub fn insert(&mut self, block_idx: u64, data: Arc<[u8]>) {
        if self.blocks.contains_key(&block_idx) {
            return;
        }
        while self.blocks.len() >= self.max_blocks {
            if let Some(old) = self.order.pop_front() {
                if let Some(removed) = self.blocks.remove(&old) {
                    self.metrics
                        .master_cache_bytes
                        .fetch_sub(removed.len() as u64, Ordering::Relaxed);
                }
            } else {
                break;
            }
        }
        let len = data.len() as u64;
        self.blocks.insert(block_idx, data);
        self.order.push_back(block_idx);
        self.metrics.master_cache_bytes.fetch_add(len, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writeback_ram_ssd_spill_and_reset_wipes_everything() {
        let tmp = std::env::temp_dir().join(format!("arwan-wb-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let metrics = Arc::new(WritebackMetrics::default());

        // Budget only 2 pages (8 KiB) so writing 4 pages forces SSD eviction!
        let mut wb = VolatileWritebackVolume::new(
            &tmp,
            "client-test",
            1024 * 1024,
            2 * WB_PAGE_SIZE,
            Arc::clone(&metrics),
        )
        .unwrap();

        let p0 = vec![0x11u8; WB_PAGE_SIZE];
        let p1 = vec![0x22u8; WB_PAGE_SIZE];
        let p2 = vec![0x33u8; WB_PAGE_SIZE];
        let p3 = vec![0x44u8; WB_PAGE_SIZE];

        wb.write_range(0, &p0).unwrap();
        wb.write_range(WB_PAGE_SIZE as u64, &p1).unwrap();
        wb.write_range((2 * WB_PAGE_SIZE) as u64, &p2).unwrap();
        wb.write_range((3 * WB_PAGE_SIZE) as u64, &p3).unwrap();

        assert!(metrics.evictions_to_ssd.load(Ordering::Relaxed) >= 2);
        assert_eq!(wb.read_range(0, WB_PAGE_SIZE).unwrap(), p0); // from SSD spill!
        assert_eq!(wb.read_range((3 * WB_PAGE_SIZE) as u64, WB_PAGE_SIZE).unwrap(), p3); // from RAM!

        // Simulate client reboot -> reset discards ALL RAM + SSD data!
        let ssd_path = wb.ssd_path.clone();
        wb.reset();
        assert!(!ssd_path.exists(), "SSD scratch file must be deleted on reset");
        assert_eq!(wb.read_range(0, WB_PAGE_SIZE).unwrap(), vec![0u8; WB_PAGE_SIZE]);
        assert_eq!(wb.read_range((3 * WB_PAGE_SIZE) as u64, WB_PAGE_SIZE).unwrap(), vec![0u8; WB_PAGE_SIZE]);

        drop(wb);
        assert_eq!(metrics.active_volumes.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.ram_bytes_used.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.ssd_bytes_used.load(Ordering::Relaxed), 0);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn master_read_cache_and_super_mode_lock() {
        let metrics = Arc::new(WritebackMetrics::default());
        let mut cache = MasterReadCache::new(1024 * 1024, Arc::clone(&metrics));
        assert!(cache.get(0).is_none());
        cache.insert(0, Arc::from(vec![7u8; MASTER_CACHE_BLOCK].into_boxed_slice()));
        assert!(cache.get(0).is_some());
        assert_eq!(metrics.master_cache_misses.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.master_cache_hits.load(Ordering::Relaxed), 1);

        let lock = SuperModeLock::default();
        assert!(lock.try_acquire());
        assert!(!lock.try_acquire(), "second Super Mode writer must be blocked");
        lock.release();
        assert!(lock.try_acquire());
    }
}
