//! Optional fragment cache. Blood's default is off; `--cache` or `BGREP_CACHE=1`
//! enables a conservative trigram skip that never drops a possible match.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static CACHE: Mutex<Option<HashMap<PathBuf, FileRow>>> = Mutex::new(None);

#[derive(Clone)]
struct FileRow {
    size: u64,
    mtime: u64,
    trigrams: Vec<u32>,
}

pub fn enabled(flag: bool) -> bool {
    flag || std::env::var_os("BGREP_CACHE").map(|v| v == "1").unwrap_or(false)
}

pub fn may_skip(path: &Path, needles: &[Vec<u8>], enabled: bool) -> bool {
    if !enabled || needles.is_empty() {
        return false;
    }
    let req: Vec<u32> = needles
        .iter()
        .filter(|n| n.len() >= 3)
        .flat_map(|n| trigrams(n))
        .collect();
    if req.is_empty() {
        return false;
    }
    let Some(row) = load_row(path) else {
        return false;
    };
    req.iter().any(|t| !row.trigrams.contains(t))
}

pub fn remember(path: &Path, data: &[u8], enabled: bool) {
    if !enabled {
        return;
    }
    let meta = fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(data.len() as u64);
    let mtime = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let row = FileRow {
        size,
        mtime,
        trigrams: unique_trigrams(data),
    };
    let mut cache = CACHE.lock().unwrap();
    cache.get_or_insert_with(HashMap::new).insert(path.to_path_buf(), row);
}

fn load_row(path: &Path) -> Option<FileRow> {
    let meta = fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    {
        let cache = CACHE.lock().unwrap();
        if let Some(map) = cache.as_ref() {
            if let Some(row) = map.get(path) {
                if row.size == size && row.mtime == mtime {
                    return Some(row.clone());
                }
            }
        }
    }
    None
}

fn trigrams(data: &[u8]) -> Vec<u32> {
    if data.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for w in data.windows(3) {
        out.push(((w[0] as u32) << 16) | ((w[1] as u32) << 8) | w[2] as u32);
    }
    out
}

fn unique_trigrams(data: &[u8]) -> Vec<u32> {
    let mut t = trigrams(data);
    t.sort_unstable();
    t.dedup();
    t
}
