use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_RAM_CACHE_BYTES: usize = 64 * 1024 * 1024; // 64 MB
const MAX_SINGLE_FILE_BYTES: usize = 8 * 1024 * 1024; // 8 MB per cached file
const WEB_CACHE_TTL_SECS: u64 = 3600; // 1 hour

struct CachedFile {
    len: u64,
    mtime_nanos: u128,
    bytes: Arc<Vec<u8>>,
    last_access: u64,
}

pub struct FileCache {
    entries: RwLock<HashMap<PathBuf, CachedFile>>,
    total_bytes: AtomicU64,
    clock: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl FileCache {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            total_bytes: AtomicU64::new(0),
            clock: AtomicU64::new(1),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    fn metadata_sig(path: &Path) -> std::io::Result<(u64, u128)> {
        let meta = fs::metadata(path)?;
        let len = meta.len();
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Ok((len, mtime_nanos))
    }

    pub fn read_bytes(&self, path: &Path) -> std::io::Result<(Arc<Vec<u8>>, bool)> {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let (len, mtime_nanos) = Self::metadata_sig(&canonical)?;

        if (len as usize) <= MAX_SINGLE_FILE_BYTES {
            let tick = self.clock.fetch_add(1, Ordering::Relaxed);
            if let Ok(guard) = self.entries.read() {
                if let Some(entry) = guard.get(&canonical) {
                    if entry.len == len && entry.mtime_nanos == mtime_nanos {
                        self.hits.fetch_add(1, Ordering::Relaxed);
                        return Ok((Arc::clone(&entry.bytes), true));
                    }
                }
            }

            let raw = fs::read(&canonical)?;
            let arc = Arc::new(raw);
            self.misses.fetch_add(1, Ordering::Relaxed);

            if let Ok(mut guard) = self.entries.write() {
                if let Some(old) = guard.remove(&canonical) {
                    self.total_bytes
                        .fetch_sub(old.bytes.len() as u64, Ordering::Relaxed);
                }
                let new_size = arc.len() as u64;
                // Evict oldest entries if over 64 MB budget
                while self.total_bytes.load(Ordering::Relaxed) + new_size
                    > MAX_RAM_CACHE_BYTES as u64
                    && !guard.is_empty()
                {
                    let oldest_key = guard
                        .iter()
                        .min_by_key(|(_, v)| v.last_access)
                        .map(|(k, _)| k.clone());
                    if let Some(k) = oldest_key {
                        if let Some(evicted) = guard.remove(&k) {
                            self.total_bytes
                                .fetch_sub(evicted.bytes.len() as u64, Ordering::Relaxed);
                        }
                    } else {
                        break;
                    }
                }

                guard.insert(
                    canonical,
                    CachedFile {
                        len,
                        mtime_nanos,
                        bytes: Arc::clone(&arc),
                        last_access: tick,
                    },
                );
                self.total_bytes.fetch_add(new_size, Ordering::Relaxed);
            }

            Ok((arc, false))
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            let raw = fs::read(&canonical)?;
            Ok((Arc::new(raw), false))
        }
    }

    pub fn read_to_string(&self, path: &Path) -> std::io::Result<(String, bool)> {
        let (bytes, hit) = self.read_bytes(path)?;
        let text = match std::str::from_utf8(&bytes) {
            Ok(s) => s.to_string(),
            Err(_) => String::from_utf8_lossy(&bytes).into_owned(),
        };
        Ok((text, hit))
    }

    pub fn invalidate(&self, path: &Path) {
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Ok(mut guard) = self.entries.write() {
            if let Some(old) = guard.remove(&canonical) {
                self.total_bytes
                    .fetch_sub(old.bytes.len() as u64, Ordering::Relaxed);
            }
        }
    }

    pub fn stats(&self) -> (usize, u64, u64, u64) {
        let count = self.entries.read().map(|g| g.len()).unwrap_or(0);
        (
            count,
            self.total_bytes.load(Ordering::Relaxed),
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedWebPage {
    pub url: String,
    pub fetched_at_unix: u64,
    pub title: String,
    pub raw_bytes: usize,
    pub markdown: String,
    pub raw_body: String,
}

pub struct WebCache {
    mem: RwLock<HashMap<String, CachedWebPage>>,
    dir: PathBuf,
}

impl WebCache {
    pub fn new() -> Self {
        let dir = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("boltsh")
            .join("webcache");
        let _ = fs::create_dir_all(&dir);
        Self {
            mem: RwLock::new(HashMap::new()),
            dir,
        }
    }

    fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn key_path(&self, url: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(url.as_bytes());
        let hex = format!("{:x}", hasher.finalize());
        self.dir.join(format!("{}.json", hex))
    }

    pub fn get(&self, url: &str) -> Option<CachedWebPage> {
        let now = Self::now_unix();
        if let Ok(guard) = self.mem.read() {
            if let Some(page) = guard.get(url) {
                if now.saturating_sub(page.fetched_at_unix) < WEB_CACHE_TTL_SECS {
                    return Some(page.clone());
                }
            }
        }
        let path = self.key_path(url);
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(page) = serde_json::from_str::<CachedWebPage>(&content) {
                if now.saturating_sub(page.fetched_at_unix) < WEB_CACHE_TTL_SECS {
                    if let Ok(mut guard) = self.mem.write() {
                        guard.insert(url.to_string(), page.clone());
                    }
                    return Some(page);
                }
            }
        }
        None
    }

    pub fn put(&self, page: CachedWebPage) {
        let path = self.key_path(&page.url);
        if let Ok(json) = serde_json::to_string(&page) {
            let _ = fs::write(&path, json);
        }
        if let Ok(mut guard) = self.mem.write() {
            guard.insert(page.url.clone(), page);
        }
    }
}

/// Ring-buffer store for compressed command outputs (`@out1`, `@out2`, ...),
/// persisted to %LOCALAPPDATA%\boltsh\outcache so even CLI / cross-process drilldowns work.
pub struct OutputStore {
    mem: RwLock<HashMap<String, String>>,
    counter: AtomicU64,
    dir: PathBuf,
}

impl OutputStore {
    pub fn new() -> Self {
        let dir = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("boltsh")
            .join("outcache");
        let _ = fs::create_dir_all(&dir);
        Self {
            mem: RwLock::new(HashMap::new()),
            counter: AtomicU64::new(1),
            dir,
        }
    }

    pub fn save(&self, raw_text: &str) -> String {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let id = format!("@out{}", (n % 32).max(1));
        if let Ok(mut guard) = self.mem.write() {
            guard.insert(id.clone(), raw_text.to_string());
        }
        let disk = self.dir.join(format!("{}.txt", id.trim_start_matches('@')));
        let _ = fs::write(disk, raw_text);
        id
    }

    pub fn get(&self, id: &str) -> Option<String> {
        if !id.starts_with("@out") {
            return None;
        }
        if let Ok(guard) = self.mem.read() {
            if let Some(v) = guard.get(id) {
                return Some(v.clone());
            }
        }
        let disk = self.dir.join(format!("{}.txt", id.trim_start_matches('@')));
        fs::read_to_string(disk).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_cache_hits_and_invalidates_on_edit() {
        let cache = FileCache::new();
        let tmp = std::env::temp_dir().join(format!(
            "boltsh_cache_test_{}.txt",
            std::process::id()
        ));
        fs::write(&tmp, "hello v1").unwrap();
        let (s1, hit1) = cache.read_to_string(&tmp).unwrap();
        assert_eq!(s1, "hello v1");
        assert!(!hit1);

        let (s2, hit2) = cache.read_to_string(&tmp).unwrap();
        assert_eq!(s2, "hello v1");
        assert!(hit2);

        fs::write(&tmp, "hello version 2 (longer)").unwrap();
        let (s3, hit3) = cache.read_to_string(&tmp).unwrap();
        assert_eq!(s3, "hello version 2 (longer)");
        assert!(!hit3);

        let _ = fs::remove_file(&tmp);
    }
}
