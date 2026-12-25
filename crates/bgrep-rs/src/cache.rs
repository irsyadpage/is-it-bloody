//! Optional skip cache for the fast implementation.
//!
//! Default is off. `--cache` or `BGREP_CACHE=1` records whether a file can
//! contain a required literal. A later run skips the file only when size and
//! mtime still match and that required literal was absent. A possible match
//! is never dropped. The on-disk layout is local to this crate; it does not
//! copy Blood's fragment snapshot.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use crate::matcher::Matcher;

const MAGIC: &[u8] = b"BGRSC1\n";

#[derive(Clone, Debug)]
struct Row {
    size: u64,
    mtime_ns: u64,
    req_hash: u64,
    absent: bool,
}

static STATE: Mutex<Option<Cache>> = Mutex::new(None);

struct Cache {
    path: PathBuf,
    rows: HashMap<String, Row>,
    dirty: bool,
}

pub fn required_needles(matcher: &Matcher) -> Vec<Vec<u8>> {
    if matcher.invert() {
        return Vec::new();
    }
    if let Some(needle) = matcher.literal() {
        if needle.is_empty() {
            return Vec::new();
        }
        return vec![needle.to_vec()];
    }
    matcher
        .prefilters()
        .iter()
        .filter(|n| !n.is_empty())
        .cloned()
        .collect()
}

pub fn open(enabled: bool) {
    let mut slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !enabled {
        *slot = None;
        return;
    }
    let path = cache_path();
    let rows = load(&path).unwrap_or_default();
    *slot = Some(Cache {
        path,
        rows,
        dirty: false,
    });
}

pub fn can_skip(path: &Path, needles: &[Vec<u8>]) -> bool {
    if needles.is_empty() {
        return false;
    }
    let Some(meta) = file_stamp(path) else {
        return false;
    };
    let key = path_key(path);
    let hash = needle_hash(needles);
    let slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = slot.as_ref() else {
        return false;
    };
    match cache.rows.get(&key) {
        Some(row) if row.size == meta.0 && row.mtime_ns == meta.1 && row.req_hash == hash => {
            row.absent
        }
        _ => false,
    }
}

pub fn record(path: &Path, needles: &[Vec<u8>], data: &[u8]) {
    if needles.is_empty() {
        return;
    }
    let Some(meta) = file_stamp(path) else {
        return;
    };
    let absent = !needles.iter().any(|n| contains(data, n));
    let key = path_key(path);
    let mut slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = slot.as_mut() else {
        return;
    };
    cache.rows.insert(
        key,
        Row {
            size: meta.0,
            mtime_ns: meta.1,
            req_hash: needle_hash(needles),
            absent,
        },
    );
    cache.dirty = true;
}

pub fn flush() {
    let mut slot = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cache) = slot.as_mut() else {
        return;
    };
    if !cache.dirty {
        return;
    }
    if let Some(parent) = cache.path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&cache.path, encode(&cache.rows));
    cache.dirty = false;
}

fn contains(data: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    memchr::memmem::find(data, needle).is_some()
}

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((meta.len(), mtime))
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn needle_hash(needles: &[Vec<u8>]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for n in needles {
        for &b in n {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn cache_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("BGREP_CACHE_DIR") {
        return PathBuf::from(dir).join("bgrep-rs.cache");
    }
    if let Some(dir) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(dir).join("bgrep-rs").join("files.cache");
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home)
            .join(".cache")
            .join("bgrep-rs")
            .join("files.cache");
    }
    std::env::temp_dir().join("bgrep-rs-files.cache")
}

fn load(path: &Path) -> Option<HashMap<String, Row>> {
    let data = fs::read(path).ok()?;
    if !data.starts_with(MAGIC) {
        return None;
    }
    let mut rows = HashMap::new();
    let mut i = MAGIC.len();
    while i < data.len() {
        let key_len = read_u32(&data, &mut i)? as usize;
        if i + key_len > data.len() {
            return None;
        }
        let key = String::from_utf8(data[i..i + key_len].to_vec()).ok()?;
        i += key_len;
        let size = read_u64(&data, &mut i)?;
        let mtime_ns = read_u64(&data, &mut i)?;
        let req_hash = read_u64(&data, &mut i)?;
        let absent = *data.get(i)? != 0;
        i += 1;
        rows.insert(
            key,
            Row {
                size,
                mtime_ns,
                req_hash,
                absent,
            },
        );
    }
    Some(rows)
}

fn encode(rows: &HashMap<String, Row>) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for (key, row) in rows {
        out.extend_from_slice(&(key.len() as u32).to_le_bytes());
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(&row.size.to_le_bytes());
        out.extend_from_slice(&row.mtime_ns.to_le_bytes());
        out.extend_from_slice(&row.req_hash.to_le_bytes());
        out.push(u8::from(row.absent));
    }
    out
}

fn read_u32(data: &[u8], i: &mut usize) -> Option<u32> {
    let bytes = data.get(*i..*i + 4)?;
    *i += 4;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_u64(data: &[u8], i: &mut usize) -> Option<u64> {
    let bytes = data.get(*i..*i + 8)?;
    *i += 8;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn cache_skips_only_when_required_literal_is_absent() {
        let dir = std::env::temp_dir().join(format!(
            "bgrep-rs-cache-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("BGREP_CACHE_DIR", &dir);
        let miss = dir.join("miss.txt");
        let hit = dir.join("hit.txt");
        fs::write(&miss, b"no match here\n").unwrap();
        fs::write(&hit, b"has NEEDLE_A\n").unwrap();
        let cli = Cli {
            pattern: "NEEDLE_A".into(),
            cache: true,
            ..Cli::default()
        };
        let matcher = Matcher::new(&cli).unwrap();
        let needles = required_needles(&matcher);
        open(true);
        assert!(!can_skip(&miss, &needles));
        record(&miss, &needles, b"no match here\n");
        record(&hit, &needles, b"has NEEDLE_A\n");
        flush();
        open(true);
        assert!(can_skip(&miss, &needles));
        assert!(!can_skip(&hit, &needles));
        let _ = fs::remove_dir_all(&dir);
    }
}
