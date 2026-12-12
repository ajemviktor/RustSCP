use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime};

pub struct WatchedFile {
    pub local_path: PathBuf,
    pub remote_path: String,
    pub last_mtime: Option<SystemTime>,
    pub last_len: u64,
    pub last_upload: Instant,
}

pub struct EditWatcher {
    files: HashMap<PathBuf, WatchedFile>,
    temp_root: PathBuf,
}

impl EditWatcher {
    pub fn new() -> Self {
        let temp_root = std::env::temp_dir().join("rustscp_edit");
        let _ = fs::create_dir_all(&temp_root);
        Self {
            files: HashMap::new(),
            temp_root,
        }
    }

    pub fn temp_path_for(&self, remote_path: &str) -> PathBuf {
        let sanitized = remote_path
            .trim_start_matches('/')
            .replace('/', "__")
            .replace(':', "_");
        self.temp_root.join(sanitized)
    }

    pub fn track(&mut self, local_path: PathBuf, remote_path: String) {
        let meta = fs::metadata(&local_path).ok();
        let last_mtime = meta.as_ref().and_then(|m| m.modified().ok());
        let last_len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        self.files.insert(
            local_path.clone(),
            WatchedFile {
                local_path,
                remote_path,
                last_mtime,
                last_len,
                last_upload: Instant::now(),
            },
        );
    }

    pub fn poll_changed(&mut self) -> Vec<(PathBuf, String)> {
        let mut changed = Vec::new();
        let now = Instant::now();
        for w in self.files.values_mut() {
            if now.duration_since(w.last_upload).as_millis() < 600 {
                continue;
            }
            let Ok(meta) = fs::metadata(&w.local_path) else {
                continue;
            };
            let mtime = meta.modified().ok();
            let len = meta.len();
            if mtime != w.last_mtime || len != w.last_len {
                w.last_mtime = mtime;
                w.last_len = len;
                w.last_upload = now;
                changed.push((w.local_path.clone(), w.remote_path.clone()));
            }
        }
        changed
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn clear(&mut self) {
        self.files.clear();
        let _ = fs::remove_dir_all(&self.temp_root);
        let _ = fs::create_dir_all(&self.temp_root);
    }
}

impl Drop for EditWatcher {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp_root);
    }
}
