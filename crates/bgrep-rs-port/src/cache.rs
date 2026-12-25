//! Optional persistent fragment cache (`TFRGBGC2` + `DSN3`).
//!
//! Default is off. `--cache` or `BGREP_CACHE=1` writes Blood's on-disk
//! snapshot: 96-byte header, inode-keyed file rows, trigram follower slots,
//! racy-git metadata checks, and optional directory snapshots. A skip is
//! allowed only when live `(dev, ino, mtime_ns, ctime_ns, size)` still match
//! and a required trigram is absent, so a possible match is never dropped.
//!
//! Format notes versus Blood:
//! - Header, row, hash, footer, and `DSN3` layouts match Blood byte-for-byte
//!   on Unix (little-endian, xxHash64 seed `MAGIC_V2`).
//! - Windows has no `dev`/`ino`/`ctime` in the Unix sense. This port stores
//!   volume serial as `dev`, file index as `ino`, last-write time as mtime,
//!   and creation time as ctime. Blood itself disables the cache on Windows
//!   (`target_os >= 2`); this port still writes the same layout so `--cache`
//!   persists across runs.
//! - xxHash64 is the public XXH64 algorithm. Directory-snapshot ignore
//!   signatures mix the same ignore-file stats Blood uses; a mismatch simply
//!   falls back to a live listing.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cli::{Cli, Encoding, Mode, SortMode};
use crate::matcher::Matcher;

const FRAG_MAX_SLOTS: usize = 8;
const FRAG_DESC_FOLD: u32 = 0x0001_0000;
const HEADER_V2: usize = 96;
const ROW_V2: usize = 64;
const FOOTER_V2: usize = 8;
const MAX_ROWS_V2: usize = 1_000_000;
const BINARY_ROW: u32 = 0x8000_0000;
const MAGIC_V2: u64 = 0x3243_4742_4752_4654;
const FIB_HASH: u64 = 0x9e37_79b9_7f4a_7c15;
const DIR_MAGIC: u32 = 0x334E_5344;
const DIR_HEADER: usize = 32;
const DIR_REC_HDR: usize = 48;
const MAX_DIRS_V2: usize = 250_000;
const MAX_DIR_BLOB_V2: usize = 32_000_000;
const CACHE_MAX_FILES: usize = 32;

static STATE: Mutex<Option<CacheState>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct TrigramReq {
    desc: u32,
    bit: u32,
    slot: u8,
}

#[derive(Clone)]
struct FragmentPlan {
    is_and: bool,
    reqs: Vec<TrigramReq>,
}

#[derive(Clone)]
struct FileKey {
    dev: u64,
    ino: u64,
    mtime: u64,
    ctime: u64,
    size: u32,
    is_file: bool,
}

struct Loaded {
    bytes: Vec<u8>,
    written: u64,
    header_before: u64,
    row_count: usize,
    table_len: usize,
    table_mask: usize,
    rows_off: usize,
    dir_section_off: usize,
    dir_has_loaded: bool,
    dir_count: usize,
    dir_table_len: usize,
    dir_table_mask: usize,
    dir_blob_off: usize,
    dir_blob_end: usize,
    active_slot_count: usize,
    active_descs: [u32; 8],
}

struct CacheState {
    path: PathBuf,
    root_dev: u64,
    root_ino: u64,
    plan: FragmentPlan,
    before: u64,
    loaded: Option<Loaded>,
    evicted_mask: u16,
    active_slot_count: usize,
    active_descs: [u32; 8],
    dir_snap_ok: bool,
    dir_filter_sig: u64,
    log_rows: Vec<u8>,
    log_dirs: Vec<u8>,
    dirty: bool,
}

#[derive(Clone, Debug)]
pub struct DirSnap {
    pub dirs: Vec<std::ffi::OsString>,
    pub files: Vec<std::ffi::OsString>,
}

pub fn enabled(flag: bool) -> bool {
    if std::env::var_os("BGREP_NO_CACHE").map(|v| v == "1").unwrap_or(false) {
        return false;
    }
    flag || std::env::var_os("BGREP_CACHE").map(|v| v == "1").unwrap_or(false)
}

pub fn begin(cli: &Cli, matcher: &Matcher, paths: &[String]) {
    *STATE.lock().unwrap() = None;
    if !enabled(cli.cache) {
        return;
    }
    if paths.len() != 1
        || cli.search_zip
        || cli.text
        || cli.binary
        || cli.invert
        || cli.passthru
        || cli.include_zero
        || cli.null_data
        || cli.multiline
        || cli.json
        || cli.stats
        || cli.crlf
        || cli.sort != SortMode::None
        || cli.encoding != Encoding::Auto
        || cli.follow
        || cli.mode == Mode::Files
        || cli.mode == Mode::FilesWithoutMatch
        || cli.files_mode
    {
        return;
    }
    let Some(plan) = fragment_plan(matcher, cli) else {
        return;
    };
    let Some(dir) = cache_dir() else {
        return;
    };
    let root = Path::new(&paths[0]);
    let Ok(meta) = file_key(root) else {
        return;
    };
    if meta.is_file {
        return;
    }
    let path = dir.join(format!("fragments-{}-{}.v2.bin", meta.dev, meta.ino));
    let now = now_ns();
    if now == 0 {
        return;
    }
    let before = now / 1_000_000_000 * 1_000_000_000;
    let (dir_snap_ok, dir_filter_sig) = compute_dir_filter_sig(cli, root, before);
    let mut state = CacheState {
        path,
        root_dev: meta.dev,
        root_ino: meta.ino,
        plan,
        before,
        loaded: None,
        evicted_mask: 0,
        active_slot_count: 0,
        active_descs: [0; 8],
        dir_snap_ok,
        dir_filter_sig,
        log_rows: Vec::new(),
        log_dirs: Vec::new(),
        dirty: false,
    };
    state.loaded = load_generation(&state);
    if state.loaded.is_none() {
        prune_cache_dir(&dir, &state.path);
    }
    resolve_plan_slots(&mut state);
    *STATE.lock().unwrap() = Some(state);
}

pub fn finish() {
    let mut guard = STATE.lock().unwrap();
    if let Some(state) = guard.as_mut() {
        let _ = save_fragments(state);
    }
    *guard = None;
}

pub fn may_skip(path: &Path, _needles: &[Vec<u8>], enabled_flag: bool) -> bool {
    if !enabled_flag {
        return false;
    }
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return false;
    };
    matches!(probe_path(state, path), Probe::Skip)
}

pub fn remember(path: &Path, data: &[u8], enabled_flag: bool) {
    if !enabled_flag {
        return;
    }
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return;
    };
    learn_path(state, path, data, data.contains(&0));
}

pub fn probe_dir_snap(dir: &Path) -> Option<DirSnap> {
    let guard = STATE.lock().unwrap();
    let state = guard.as_ref()?;
    probe_dir(state, dir)
}

pub fn record_dir_snap(dir: &Path, dirs: &[std::ffi::OsString], files: &[std::ffi::OsString]) {
    let mut guard = STATE.lock().unwrap();
    let Some(state) = guard.as_mut() else {
        return;
    };
    record_dir(state, dir, dirs, files);
}

enum Probe {
    Skip,
    Search,
}

fn fragment_plan(matcher: &Matcher, cli: &Cli) -> Option<FragmentPlan> {
    let fold = matcher.fold();
    if let Some(needle) = matcher.literal() {
        return plan_single_literal(needle, fold, cli.no_unicode);
    }
    let arms: Vec<Vec<u8>> = if !matcher.hints().is_empty() {
        matcher.hints().to_vec()
    } else {
        return None;
    };
    plan_choices(&arms, fold, cli.no_unicode)
}

fn plan_single_literal(lit: &[u8], fold: bool, no_unicode: bool) -> Option<FragmentPlan> {
    let (s, e) = safe_lit_span(lit, fold, no_unicode);
    if e - s < 3 {
        return None;
    }
    let sub = &lit[s..e];
    let p1 = best_trigram_pos(sub, fold);
    let r1 = make_trigram_req(sub, p1, fold);
    let mut reqs = vec![r1];
    if sub.len() >= 5 || (fold && sub.len() >= 4) {
        let mut p2 = sub.len();
        let mut p2_cost = u64::MAX;
        for pos in 0..sub.len() - 2 {
            if pos == p1 {
                continue;
            }
            let d = trigram_desc(sub[pos], sub[pos + 1], fold);
            if d == r1.desc {
                continue;
            }
            let overlap = if (pos > p1 && pos - p1 < 2) || (p1 > pos && p1 - pos < 2) {
                500
            } else {
                0
            };
            let cost = trigram_cost(sub, pos, fold) + overlap;
            if cost < p2_cost {
                p2 = pos;
                p2_cost = cost;
            }
        }
        if p2 < sub.len() {
            reqs.push(make_trigram_req(sub, p2, fold));
        }
    }
    Some(FragmentPlan { is_and: true, reqs })
}

fn plan_choices(arms: &[Vec<u8>], fold: bool, no_unicode: bool) -> Option<FragmentPlan> {
    if arms.is_empty() || arms.len() > FRAG_MAX_SLOTS {
        return None;
    }
    if arms.len() == 1 {
        return plan_single_literal(&arms[0], fold, no_unicode);
    }
    let mut reqs: Vec<TrigramReq> = Vec::new();
    for arm in arms {
        let (s, e) = safe_lit_span(arm, fold, no_unicode);
        if e - s < 3 {
            return None;
        }
        let sub = &arm[s..e];
        let pos = best_trigram_pos(sub, fold);
        let r = make_trigram_req(sub, pos, fold);
        if let Some(existing) = reqs.iter_mut().find(|x| x.desc == r.desc) {
            existing.bit |= r.bit;
        } else {
            reqs.push(r);
        }
    }
    if reqs.is_empty() {
        return None;
    }
    Some(FragmentPlan {
        is_and: reqs.len() == 1,
        reqs,
    })
}

fn safe_lit_span(lit: &[u8], fold: bool, no_unicode: bool) -> (usize, usize) {
    let mut best_s = 0usize;
    let mut best_e = 0usize;
    let mut cur_s = 0usize;
    for (i, &b) in lit.iter().enumerate() {
        let bad = if !fold {
            b == b'\n'
        } else if no_unicode {
            b == b'\n' || b >= 128
        } else {
            b == b'\n' || b == b's' || b == b'S' || b == b'k' || b == b'K' || b >= 128
        };
        if bad {
            if i - cur_s > best_e - best_s {
                best_s = cur_s;
                best_e = i;
            }
            cur_s = i + 1;
        }
    }
    if lit.len() - cur_s > best_e - best_s {
        best_s = cur_s;
        best_e = lit.len();
    }
    (best_s, best_e)
}

fn lower_ascii(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b + 32
    } else {
        b
    }
}

fn follower_bit32(last: u8) -> u32 {
    1u32 << ((((last as u64).wrapping_mul(2_654_435_761)) >> 27) & 31)
}

fn trigram_desc(b0: u8, b1: u8, fold: bool) -> u32 {
    if fold {
        (lower_ascii(b0) as u32) | ((lower_ascii(b1) as u32) << 8) | FRAG_DESC_FOLD
    } else {
        (b0 as u32) | ((b1 as u32) << 8)
    }
}

fn byte_freq_cost(b: u8, fold: bool) -> u64 {
    if fold && b.is_ascii_alphabetic() {
        let lo = lower_ascii(b);
        BYTE_FREQ[lo as usize] as u64 + BYTE_FREQ[(lo - 32) as usize] as u64
    } else {
        BYTE_FREQ[b as usize] as u64
    }
}

fn trigram_cost(lit: &[u8], pos: usize, fold: bool) -> u64 {
    let c0 = byte_freq_cost(lit[pos], fold);
    let c1 = byte_freq_cost(lit[pos + 1], fold);
    let c2 = byte_freq_cost(lit[pos + 2], fold);
    (c0 + c1) * 2 + c2
}

fn make_trigram_req(lit: &[u8], pos: usize, fold: bool) -> TrigramReq {
    let desc = trigram_desc(lit[pos], lit[pos + 1], fold);
    let last = if fold {
        lower_ascii(lit[pos + 2])
    } else {
        lit[pos + 2]
    };
    TrigramReq {
        desc,
        bit: follower_bit32(last),
        slot: 255,
    }
}

fn best_trigram_pos(lit: &[u8], fold: bool) -> usize {
    let mut best = 0usize;
    let mut best_cost = trigram_cost(lit, 0, fold);
    for pos in 1..lit.len() - 2 {
        let cost = trigram_cost(lit, pos, fold);
        if cost < best_cost {
            best = pos;
            best_cost = cost;
        }
    }
    best
}

fn partition_bits32(data: &[u8], desc: u32) -> u32 {
    if data.len() < 3 {
        return 0;
    }
    let fold = desc & FRAG_DESC_FOLD != 0;
    let a = (desc & 255) as u8;
    let b = ((desc >> 8) & 255) as u8;
    let mut bits = 0u32;
    if !fold {
        let mut i = 0usize;
        while i + 2 < data.len() {
            if data[i] == a && data[i + 1] == b {
                bits |= follower_bit32(data[i + 2]);
            }
            i += 1;
        }
    } else {
        let ma = if a.is_ascii_lowercase() { 32 } else { 0 };
        let mb = if b.is_ascii_lowercase() { 32 } else { 0 };
        let mut i = 0usize;
        while i + 2 < data.len() {
            if (data[i] | ma) == a && (data[i + 1] | mb) == b {
                bits |= follower_bit32(lower_ascii(data[i + 2]));
            }
            i += 1;
        }
    }
    bits
}

fn cache_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("BGREP_CACHE_DIR") {
        let p = PathBuf::from(custom);
        if p.is_absolute() {
            return Some(p);
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            return Some(p.join("bgrep"));
        }
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let p = PathBuf::from(home);
    if p.is_absolute() {
        Some(p.join(".cache").join("bgrep"))
    } else {
        None
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn file_key(path: &Path) -> io::Result<FileKey> {
    let meta = fs::symlink_metadata(path)?;
    file_key_from_meta(path, &meta)
}

fn file_key_from_meta(path: &Path, meta: &fs::Metadata) -> io::Result<FileKey> {
    let _ = path;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mtime = (meta.mtime() as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec() as u64);
        let ctime = (meta.ctime() as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.ctime_nsec() as u64);
        Ok(FileKey {
            dev: meta.dev(),
            ino: meta.ino(),
            mtime,
            ctime,
            size: meta.len().min(u32::MAX as u64) as u32,
            is_file: meta.is_file(),
        })
    }
    #[cfg(windows)]
    {
        windows_file_key(path, meta)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Ok(FileKey {
            dev: 0,
            ino: 0,
            mtime,
            ctime: mtime,
            size: meta.len().min(u32::MAX as u64) as u32,
            is_file: meta.is_file(),
        })
    }
}

#[cfg(windows)]
fn windows_file_key(path: &Path, meta: &fs::Metadata) -> io::Result<FileKey> {
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;

    let file = open_for_id(path)?;
    let mut info = WinByHandleFileInformation::default();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    let (dev, ino) = if ok != 0 {
        (
            info.volume_serial as u64,
            ((info.file_index_high as u64) << 32) | info.file_index_low as u64,
        )
    } else {
        (0, 0)
    };
    // FILETIME is 100ns ticks since 1601. Convert last-write / creation to Unix ns.
    let mtime = filetime_to_unix_ns(meta.last_write_time());
    let ctime = filetime_to_unix_ns(meta.creation_time());
    Ok(FileKey {
        dev,
        ino,
        mtime,
        ctime,
        size: meta.file_size().min(u32::MAX as u64) as u32,
        is_file: meta.is_file(),
    })
}

#[cfg(windows)]
fn open_for_id(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

#[cfg(windows)]
fn filetime_to_unix_ns(ft: u64) -> u64 {
    const EPOCH_DIFF: u64 = 116_444_736_000_000_000;
    ft.saturating_sub(EPOCH_DIFF).saturating_mul(100)
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct WinFileTime {
    low: u32,
    high: u32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct WinByHandleFileInformation {
    attributes: u32,
    creation: WinFileTime,
    access: WinFileTime,
    write: WinFileTime,
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[cfg(windows)]
extern "system" {
    fn GetFileInformationByHandle(
        handle: std::os::windows::io::RawHandle,
        info: *mut WinByHandleFileInformation,
    ) -> i32;
}

fn load_generation(state: &CacheState) -> Option<Loaded> {
    let bytes = fs::read(&state.path).ok()?;
    let n = bytes.len();
    if n < HEADER_V2 + FOOTER_V2 {
        return None;
    }
    if load_u64(&bytes, 0) != MAGIC_V2
        || load_u64(&bytes, 8) != state.root_dev
        || load_u64(&bytes, 16) != state.root_ino
        || load_u64(&bytes, 88) != xxh64(&bytes[0..88], MAGIC_V2)
    {
        return None;
    }
    let header_before = load_u64(&bytes, 24);
    let row_count = load_u32(&bytes, 32) as usize;
    let table_len = load_u32(&bytes, 36) as usize;
    let slot_count = load_u32(&bytes, 40) as usize;
    let dir_off = load_u64(&bytes, 80) as usize;
    if row_count > MAX_ROWS_V2
        || slot_count > FRAG_MAX_SLOTS
        || table_len == 0
        || table_len & (table_len - 1) != 0
    {
        return None;
    }
    let rows_off = HEADER_V2 + table_len * 4;
    let rows_end = rows_off + row_count * ROW_V2;
    if rows_end > n - FOOTER_V2 || dir_off < rows_end || dir_off > n - FOOTER_V2 {
        return None;
    }
    if load_u64(&bytes, n - FOOTER_V2) != (MAGIC_V2 ^ row_count as u64 ^ dir_off as u64) {
        return None;
    }
    let written = fs::metadata(&state.path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut active_descs = [0u32; 8];
    for s in 0..slot_count {
        active_descs[s] = load_u32(&bytes, 48 + s * 4);
    }
    let mut loaded = Loaded {
        bytes,
        written,
        header_before,
        row_count,
        table_len,
        table_mask: table_len - 1,
        rows_off,
        dir_section_off: dir_off,
        dir_has_loaded: false,
        dir_count: 0,
        dir_table_len: 0,
        dir_table_mask: 0,
        dir_blob_off: 0,
        dir_blob_end: 0,
        active_slot_count: slot_count,
        active_descs,
    };
    let dir_avail = (n - FOOTER_V2).saturating_sub(dir_off);
    if state.dir_snap_ok && dir_avail >= DIR_HEADER {
        let b = &loaded.bytes;
        if load_u32(b, dir_off) == DIR_MAGIC
            && load_u64(b, dir_off + 16) == state.dir_filter_sig
            && load_u64(b, dir_off + 24) == xxh64(&b[dir_off..dir_off + 24], MAGIC_V2)
        {
            let dc = load_u32(b, dir_off + 4) as usize;
            let dtl = load_u32(b, dir_off + 8) as usize;
            let dblob = dir_off + DIR_HEADER + dtl * 4;
            if dc <= MAX_DIRS_V2 && dtl > 0 && dtl & (dtl - 1) == 0 && dblob <= n - FOOTER_V2 {
                loaded.dir_count = dc;
                loaded.dir_table_len = dtl;
                loaded.dir_table_mask = dtl - 1;
                loaded.dir_blob_off = dblob;
                loaded.dir_blob_end = n - FOOTER_V2;
                loaded.dir_has_loaded = true;
            }
        }
    }
    Some(loaded)
}

fn resolve_plan_slots(state: &mut CacheState) {
    if let Some(loaded) = &state.loaded {
        state.active_slot_count = loaded.active_slot_count;
        state.active_descs = loaded.active_descs;
    }
    let mut pinned = 0u16;
    for req in &mut state.plan.reqs {
        req.slot = 255;
        for s in 0..state.active_slot_count {
            if state.active_descs[s] == req.desc {
                req.slot = s as u8;
                pinned |= 1 << s;
                break;
            }
        }
    }
    let mut next_victim = 0usize;
    for i in 0..state.plan.reqs.len() {
        if state.plan.reqs[i].slot != 255 {
            continue;
        }
        let d = state.plan.reqs[i].desc;
        if let Some(s) = (0..state.active_slot_count).find(|&s| state.active_descs[s] == d) {
            state.plan.reqs[i].slot = s as u8;
            continue;
        }
        if state.active_slot_count < FRAG_MAX_SLOTS {
            let s = state.active_slot_count;
            state.active_descs[s] = d;
            state.active_slot_count += 1;
            pinned |= 1 << s;
            state.plan.reqs[i].slot = s as u8;
        } else {
            while next_victim < FRAG_MAX_SLOTS && pinned & (1 << next_victim) != 0 {
                next_victim += 1;
            }
            let s = if next_victim < FRAG_MAX_SLOTS {
                next_victim
            } else {
                0
            };
            state.active_descs[s] = d;
            state.evicted_mask |= 1 << s;
            pinned |= 1 << s;
            state.plan.reqs[i].slot = s as u8;
            next_victim = s + 1;
        }
    }
}

fn fragment_key(state: &CacheState, key: &FileKey) -> Option<FileKey> {
    if !key.is_file
        || key.size == 0
        || key.size >= BINARY_ROW
        || key.ino == 0
        || key.dev != state.root_dev
        || key.mtime >= state.before
        || key.ctime >= state.before
    {
        return None;
    }
    Some(key.clone())
}

fn probe_path(state: &CacheState, path: &Path) -> Probe {
    let Some(loaded) = state.loaded.as_ref() else {
        return Probe::Search;
    };
    if loaded.table_len == 0 {
        return Probe::Search;
    }
    let Ok(live) = file_key(path) else {
        return Probe::Search;
    };
    let Some(k) = fragment_key(state, &live) else {
        return Probe::Search;
    };
    if k.mtime >= loaded.written
        || k.ctime >= loaded.written
        || k.mtime >= loaded.header_before
        || k.ctime >= loaded.header_before
    {
        return Probe::Search;
    }
    let bytes = &loaded.bytes;
    let mut i = slot_idx(k.ino, loaded.table_mask as u64) as usize;
    for _ in 0..32 {
        let entry = load_u32(bytes, HEADER_V2 + i * 4) as usize;
        if entry == 0 {
            break;
        }
        if entry > loaded.row_count {
            return Probe::Search;
        }
        let p = loaded.rows_off + (entry - 1) * ROW_V2;
        if p + ROW_V2 > bytes.len() {
            return Probe::Search;
        }
        if load_u64(bytes, p) == k.ino {
            if load_u64(bytes, p + 8) == k.mtime
                && load_u64(bytes, p + 16) == k.ctime
                && (load_u32(bytes, p + 24) & (BINARY_ROW - 1)) == k.size
                && row_tag_ok(bytes, p)
            {
                if load_u32(bytes, p + 24) & BINARY_ROW != 0 {
                    return Probe::Skip;
                }
                let valid = (load_u32(bytes, p + 28) as u16) & !state.evicted_mask;
                if state.plan.is_and {
                    let mut missing = false;
                    for req in &state.plan.reqs {
                        let s = req.slot as usize;
                        if valid & (1 << s) != 0 {
                            if load_u32(bytes, p + 32 + s * 4) & req.bit == 0 {
                                return Probe::Skip;
                            }
                        } else {
                            missing = true;
                        }
                    }
                    return if missing { Probe::Search } else { Probe::Search };
                } else {
                    let mut missing = false;
                    let mut any_hit = false;
                    for req in &state.plan.reqs {
                        let s = req.slot as usize;
                        if valid & (1 << s) != 0 {
                            if load_u32(bytes, p + 32 + s * 4) & req.bit != 0 {
                                any_hit = true;
                            }
                        } else {
                            missing = true;
                        }
                    }
                    if missing {
                        return Probe::Search;
                    }
                    return if any_hit { Probe::Search } else { Probe::Skip };
                }
            }
            return Probe::Search;
        }
        i = (i + 1) & loaded.table_mask;
    }
    Probe::Search
}

fn learn_path(state: &mut CacheState, path: &Path, data: &[u8], binary: bool) {
    if state.log_rows.len() >= ROW_V2 * MAX_ROWS_V2 {
        return;
    }
    let Ok(live) = file_key(path) else {
        return;
    };
    let Some(k) = fragment_key(state, &live) else {
        return;
    };
    let size_flags = if binary { k.size | BINARY_ROW } else { k.size };
    let mut valid = 0u16;
    let mut bits = [0u32; 8];
    if !binary {
        for req in &state.plan.reqs {
            let s = req.slot as usize;
            bits[s] = partition_bits32(data, req.desc);
            valid |= 1 << s;
        }
    }
    push_row(&mut state.log_rows, k.ino, k.mtime, k.ctime, size_flags, valid, bits);
    state.dirty = true;
}

fn probe_dir(state: &CacheState, dir: &Path) -> Option<DirSnap> {
    let loaded = state.loaded.as_ref()?;
    if !loaded.dir_has_loaded || !state.dir_snap_ok || loaded.dir_table_len == 0 {
        return None;
    }
    let live = file_key(dir).ok()?;
    if live.dev != state.root_dev || live.ino == 0 {
        return None;
    }
    if live.mtime >= state.before
        || live.ctime >= state.before
        || live.mtime >= loaded.written
        || live.ctime >= loaded.written
        || live.mtime >= loaded.header_before
        || live.ctime >= loaded.header_before
    {
        return None;
    }
    let bytes = &loaded.bytes;
    let tab_off = loaded.dir_section_off + DIR_HEADER;
    let mut i = slot_idx(live.ino, loaded.dir_table_mask as u64) as usize;
    for _ in 0..32 {
        let entry = load_u32(bytes, tab_off + i * 4) as usize;
        if entry == 0 {
            return None;
        }
        let p = loaded.dir_blob_off + (entry - 1);
        if p + DIR_REC_HDR > loaded.dir_blob_end {
            return None;
        }
        if load_u64(bytes, p) == live.ino {
            if load_u64(bytes, p + 8) != live.mtime
                || load_u64(bytes, p + 16) != live.ctime
                || load_u64(bytes, p + 24) != state.dir_filter_sig
            {
                return None;
            }
            let n_subs = load_u32(bytes, p + 32);
            let n_files = load_u32(bytes, p + 36);
            let names_len = load_u32(bytes, p + 40);
            let tag = load_u32(bytes, p + 44);
            let pay_start = p + DIR_REC_HDR;
            let pay_end = pay_start + names_len as usize;
            if pay_end > loaded.dir_blob_end {
                return None;
            }
            let payload = &bytes[pay_start..pay_end];
            if compute_dir_tag(
                live.ino,
                live.mtime,
                live.ctime,
                state.dir_filter_sig,
                n_subs,
                n_files,
                names_len,
                payload,
            ) != tag
            {
                return None;
            }
            let mut dirs = Vec::new();
            let mut files = Vec::new();
            let mut cur = 0usize;
            for _ in 0..n_subs {
                let z = payload[cur..].iter().position(|&b| b == 0)? + cur;
                if z == cur {
                    return None;
                }
                dirs.push(os_from_bytes(&payload[cur..z]));
                cur = z + 1;
            }
            for _ in 0..n_files {
                let z = payload[cur..].iter().position(|&b| b == 0)? + cur;
                if z == cur {
                    return None;
                }
                files.push(os_from_bytes(&payload[cur..z]));
                cur = z + 1;
            }
            if cur != payload.len() {
                return None;
            }
            return Some(DirSnap { dirs, files });
        }
        i = (i + 1) & loaded.dir_table_mask;
    }
    None
}

fn record_dir(
    state: &mut CacheState,
    dir: &Path,
    dirs: &[std::ffi::OsString],
    files: &[std::ffi::OsString],
) {
    if !state.dir_snap_ok || state.log_dirs.len() >= MAX_DIR_BLOB_V2 {
        return;
    }
    let Ok(live) = file_key(dir) else {
        return;
    };
    if live.dev != state.root_dev || live.ino == 0 {
        return;
    }
    if live.mtime >= state.before || live.ctime >= state.before {
        return;
    }
    let mut payload = Vec::new();
    for name in dirs {
        payload.extend(os_bytes(name));
        payload.push(0);
    }
    for name in files {
        payload.extend(os_bytes(name));
        payload.push(0);
    }
    if payload.len() > 0x00FF_FFFF {
        return;
    }
    let n_subs = dirs.len() as u32;
    let n_files = files.len() as u32;
    let names_len = payload.len() as u32;
    let tag = compute_dir_tag(
        live.ino,
        live.mtime,
        live.ctime,
        state.dir_filter_sig,
        n_subs,
        n_files,
        names_len,
        &payload,
    );
    push_u64(&mut state.log_dirs, live.ino);
    push_u64(&mut state.log_dirs, live.mtime);
    push_u64(&mut state.log_dirs, live.ctime);
    push_u64(&mut state.log_dirs, state.dir_filter_sig);
    push_u32(&mut state.log_dirs, n_subs);
    push_u32(&mut state.log_dirs, n_files);
    push_u32(&mut state.log_dirs, names_len);
    push_u32(&mut state.log_dirs, tag);
    state.log_dirs.extend_from_slice(&payload);
    state.dirty = true;
}

fn save_fragments(state: &mut CacheState) -> io::Result<()> {
    if !state.dirty {
        return Ok(());
    }
    if state.log_rows.len() % ROW_V2 != 0 {
        return Ok(());
    }
    let upd_count = state.log_rows.len() / ROW_V2;
    let old_count = state.loaded.as_ref().map(|l| l.row_count).unwrap_or(0);
    let mut est_rows = upd_count.max(old_count)
        + if old_count > 0 && upd_count > 0 {
            old_count / 4 + upd_count / 4
        } else {
            0
        };
    if est_rows < upd_count {
        est_rows = upd_count;
    }
    if est_rows > MAX_ROWS_V2 {
        est_rows = MAX_ROWS_V2;
    }
    if est_rows == 0 && state.log_dirs.is_empty() {
        return Ok(());
    }
    if est_rows == 0 {
        est_rows = 1;
    }
    let mut table_len = next_pow2_min(est_rows * 2);
    let mut slots = vec![0u32; table_len];
    let mut merged = Vec::new();
    let mut row_count = 0usize;

    for idx in 0..upd_count {
        if row_count >= MAX_ROWS_V2 {
            break;
        }
        let p = idx * ROW_V2;
        let ino = load_u64(&state.log_rows, p);
        let mut si = slot_idx(ino, (table_len - 1) as u64) as usize;
        for _ in 0..32 {
            if slots[si] == 0 {
                merged.extend_from_slice(&state.log_rows[p..p + ROW_V2]);
                row_count += 1;
                slots[si] = row_count as u32;
                break;
            }
            let mp = (slots[si] as usize - 1) * ROW_V2;
            if load_u64(&merged, mp) == ino {
                break;
            }
            si = (si + 1) & (table_len - 1);
        }
    }

    if let Some(loaded) = &state.loaded {
        let keep_mask = !state.evicted_mask;
        for idx in 0..old_count {
            if row_count >= MAX_ROWS_V2 {
                break;
            }
            let p = loaded.rows_off + idx * ROW_V2;
            if p + ROW_V2 > loaded.bytes.len() || !row_tag_ok(&loaded.bytes, p) {
                continue;
            }
            let ino = load_u64(&loaded.bytes, p);
            let mut si = slot_idx(ino, (table_len - 1) as u64) as usize;
            for _ in 0..32 {
                if slots[si] == 0 {
                    if state.evicted_mask == 0 {
                        merged.extend_from_slice(&loaded.bytes[p..p + ROW_V2]);
                    } else {
                        let m = load_u64(&loaded.bytes, p + 8);
                        let ch = load_u64(&loaded.bytes, p + 16);
                        let sf = load_u32(&loaded.bytes, p + 24);
                        let vs = (load_u32(&loaded.bytes, p + 28) as u16) & keep_mask;
                        let mut bits = [0u32; 8];
                        for s in 0..FRAG_MAX_SLOTS {
                            if vs & (1 << s) != 0 {
                                bits[s] = load_u32(&loaded.bytes, p + 32 + s * 4);
                            }
                        }
                        push_row(&mut merged, ino, m, ch, sf, vs, bits);
                    }
                    row_count += 1;
                    slots[si] = row_count as u32;
                    break;
                }
                let mp = (slots[si] as usize - 1) * ROW_V2;
                if load_u64(&merged, mp) == ino {
                    break;
                }
                si = (si + 1) & (table_len - 1);
            }
        }
    }

    if row_count == 0 {
        return Ok(());
    }

    let final_tlen = next_pow2_min(row_count * 2);
    if final_tlen < table_len {
        let mut fslots = vec![0u32; final_tlen];
        for r in 0..row_count {
            let ino = load_u64(&merged, r * ROW_V2);
            let mut si = slot_idx(ino, (final_tlen - 1) as u64) as usize;
            for _ in 0..32 {
                if fslots[si] == 0 {
                    fslots[si] = (r + 1) as u32;
                    break;
                }
                si = (si + 1) & (final_tlen - 1);
            }
        }
        table_len = final_tlen;
        slots = fslots;
    }

    let mut dir_blob = Vec::new();
    let mut dir_slots = Vec::new();
    let mut dir_count = 0usize;
    let mut dir_tlen = 0usize;
    if state.dir_snap_ok && (!state.log_dirs.is_empty() || state.loaded.as_ref().map(|l| l.dir_has_loaded).unwrap_or(false))
    {
        let est_dirs = state.loaded.as_ref().map(|l| l.dir_count).unwrap_or(0) + state.log_dirs.len() / 64 + 16;
        dir_tlen = next_pow2_min(est_dirs.min(MAX_DIRS_V2) * 2);
        dir_slots = vec![0u32; dir_tlen];
        merge_dir_records(&state.log_dirs, &mut dir_blob, &mut dir_slots, &mut dir_count);
        if let Some(loaded) = &state.loaded {
            if loaded.dir_has_loaded && loaded.dir_blob_end > loaded.dir_blob_off {
                merge_dir_records(
                    &loaded.bytes[loaded.dir_blob_off..loaded.dir_blob_end],
                    &mut dir_blob,
                    &mut dir_slots,
                    &mut dir_count,
                );
            }
        }
        if dir_count > 0 {
            let compact = next_pow2_min(dir_count * 2);
            if compact < dir_tlen {
                let mut cslots = vec![0u32; compact];
                let mut pos = 0usize;
                while pos + DIR_REC_HDR <= dir_blob.len() {
                    let ino = load_u64(&dir_blob, pos);
                    let nlen = load_u32(&dir_blob, pos + 40) as usize;
                    let rlen = DIR_REC_HDR + nlen;
                    if pos + rlen > dir_blob.len() {
                        break;
                    }
                    let mut si = slot_idx(ino, (compact - 1) as u64) as usize;
                    for _ in 0..32 {
                        if cslots[si] == 0 {
                            cslots[si] = (pos + 1) as u32;
                            break;
                        }
                        si = (si + 1) & (compact - 1);
                    }
                    pos += rlen;
                }
                dir_tlen = compact;
                dir_slots = cslots;
            }
        }
    }

    let dir_off = HEADER_V2 + table_len * 4 + row_count * ROW_V2;
    let mut out = Vec::new();
    push_u64(&mut out, MAGIC_V2);
    push_u64(&mut out, state.root_dev);
    push_u64(&mut out, state.root_ino);
    push_u64(&mut out, state.before);
    push_u32(&mut out, row_count as u32);
    push_u32(&mut out, table_len as u32);
    push_u32(&mut out, state.active_slot_count as u32);
    push_u32(&mut out, 1);
    for s in 0..FRAG_MAX_SLOTS {
        push_u32(&mut out, state.active_descs[s]);
    }
    push_u64(&mut out, dir_off as u64);
    let hdr_crc = xxh64(&out[0..88], MAGIC_V2);
    push_u64(&mut out, hdr_crc);
    for slot in &slots {
        push_u32(&mut out, *slot);
    }
    out.extend_from_slice(&merged);
    if dir_count > 0 {
        let dh_start = out.len();
        push_u32(&mut out, DIR_MAGIC);
        push_u32(&mut out, dir_count as u32);
        push_u32(&mut out, dir_tlen as u32);
        push_u32(&mut out, 0);
        push_u64(&mut out, state.dir_filter_sig);
        let dh_crc = xxh64(&out[dh_start..dh_start + 24], MAGIC_V2);
        push_u64(&mut out, dh_crc);
        for slot in &dir_slots {
            push_u32(&mut out, *slot);
        }
        out.extend_from_slice(&dir_blob);
    }
    push_u64(&mut out, MAGIC_V2 ^ row_count as u64 ^ dir_off as u64);

    if let Some(parent) = state.path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = state.path.with_extension("bin.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(&out)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, &state.path)?;
    Ok(())
}

fn merge_dir_records(src: &[u8], dir_blob: &mut Vec<u8>, dir_slots: &mut [u32], dir_count: &mut usize) {
    let mask = dir_slots.len().saturating_sub(1);
    let mut pos = 0usize;
    while pos + DIR_REC_HDR <= src.len() && *dir_count < MAX_DIRS_V2 {
        let ino = load_u64(src, pos);
        let names_len = load_u32(src, pos + 40) as usize;
        let rec_len = DIR_REC_HDR + names_len;
        if pos + rec_len > src.len() {
            break;
        }
        if dir_blob.len() + rec_len <= MAX_DIR_BLOB_V2 {
            let mut si = slot_idx(ino, mask as u64) as usize;
            for _ in 0..32 {
                if dir_slots[si] == 0 {
                    let boff = dir_blob.len();
                    dir_blob.extend_from_slice(&src[pos..pos + rec_len]);
                    dir_slots[si] = (boff + 1) as u32;
                    *dir_count += 1;
                    break;
                }
                let existing = dir_slots[si] as usize - 1;
                if load_u64(dir_blob, existing) == ino {
                    break;
                }
                si = (si + 1) & mask;
            }
        }
        pos += rec_len;
    }
}

fn prune_cache_dir(dir: &Path, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths = Vec::new();
    let mut written = Vec::new();
    for ent in entries.flatten() {
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("fragments-") || !name.ends_with(".bin") {
            continue;
        }
        let p = ent.path();
        if p == keep {
            continue;
        }
        if !name.ends_with(".v2.bin") {
            let _ = fs::remove_file(&p);
            continue;
        }
        let m = ent
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        paths.push(p);
        written.push(m);
    }
    if paths.len() < CACHE_MAX_FILES {
        return;
    }
    let mut gone = vec![false; paths.len()];
    for _ in 0..(paths.len() - (CACHE_MAX_FILES - 1)) {
        let mut oldest = paths.len();
        for i in 0..paths.len() {
            if !gone[i] && (oldest == paths.len() || written[i] < written[oldest]) {
                oldest = i;
            }
        }
        if oldest == paths.len() {
            break;
        }
        gone[oldest] = true;
        let _ = fs::remove_file(&paths[oldest]);
    }
}

fn compute_dir_filter_sig(cli: &Cli, root: &Path, before: u64) -> (bool, u64) {
    if cli.follow
        || cli.one_file_system
        || !cli.ignore_files.is_empty()
        || !cli.globs.is_empty()
        || !cli.types.is_empty()
        || !cli.types_not.is_empty()
        || cli.max_depth.is_some()
        || cli.max_filesize.is_some()
    {
        return (false, 0);
    }
    let flags = (cli.hidden as u64)
        | ((cli.no_ignore as u64) << 1)
        | ((cli.no_ignore_vcs as u64) << 2)
        | ((cli.no_ignore_dot as u64) << 3)
        | ((cli.no_ignore_global as u64) << 4)
        | ((cli.no_ignore_exclude as u64) << 5)
        | ((cli.no_ignore_files as u64) << 6)
        | ((cli.no_ignore_parent as u64) << 7)
        | ((cli.no_require_git as u64) << 8)
        | ((cli.ignore_file_case_insensitive as u64) << 9);
    let mut sig = (MAGIC_V2 ^ flags).wrapping_mul(FIB_HASH);
    if cli.no_ignore {
        return (true, sig);
    }
    let Ok(anchor) = fs::canonicalize(root) else {
        return (false, 0);
    };
    if !mix_dir_ignore_files(&mut sig, &anchor, before) {
        return (false, 0);
    }
    let mut cur = anchor;
    for _ in 0..256 {
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent.to_path_buf();
        let ok = if cli.no_ignore_parent {
            mix_git_dir(&mut sig, &cur, before)
        } else {
            mix_dir_ignore_files(&mut sig, &cur, before)
        };
        if !ok {
            return (false, 0);
        }
    }
    (true, sig)
}

fn mix_dir_ignore_files(sig: &mut u64, dir: &Path, before: u64) -> bool {
    mix_ignore_in_dir(sig, dir, ".gitignore", before)
        && mix_ignore_in_dir(sig, dir, ".ignore", before)
        && mix_ignore_in_dir(sig, dir, ".rgignore", before)
        && mix_git_dir(sig, dir, before)
}

fn mix_ignore_in_dir(sig: &mut u64, dir: &Path, name: &str, before: u64) -> bool {
    mix_ignore_file_stat(sig, &dir.join(name), before)
}

fn mix_ignore_file_stat(sig: &mut u64, path: &Path, before: u64) -> bool {
    *sig = (*sig ^ 0x517c_c1b7_2722_0a95).wrapping_mul(FIB_HASH);
    match file_key(path) {
        Err(_) => true,
        Ok(k) => {
            if k.mtime >= before || k.ctime >= before {
                return false;
            }
            *sig = (*sig ^ k.dev).wrapping_mul(FIB_HASH);
            *sig = (*sig ^ k.ino).wrapping_mul(FIB_HASH);
            *sig = (*sig ^ k.mtime).wrapping_mul(FIB_HASH);
            *sig = (*sig ^ k.ctime).wrapping_mul(FIB_HASH);
            *sig = (*sig ^ k.size as u64).wrapping_mul(FIB_HASH);
            true
        }
    }
}

fn mix_git_dir(sig: &mut u64, dir: &Path, before: u64) -> bool {
    let git = dir.join(".git");
    match fs::symlink_metadata(&git) {
        Err(_) => {
            *sig = (*sig ^ 0x6a09_e667_f3bc_c908).wrapping_mul(FIB_HASH);
            true
        }
        Ok(meta) => {
            let tag = if meta.is_dir() {
                1u64
            } else if meta.is_file() {
                2
            } else {
                3
            };
            *sig = (*sig ^ 0xbb67_ae85_84ca_a73b ^ tag).wrapping_mul(FIB_HASH);
            if meta.is_file() && !mix_ignore_file_stat(sig, &git, before) {
                return false;
            }
            let excl = if meta.is_dir() {
                git.join("info").join("exclude")
            } else {
                git
            };
            mix_ignore_file_stat(sig, &excl, before)
        }
    }
}

fn slot_idx(ino: u64, mask: u64) -> u64 {
    (ino.wrapping_mul(FIB_HASH) >> 16) & mask
}

fn compute_row_tag(
    ino: u64,
    modified: u64,
    changed: u64,
    size_flags: u32,
    valid_slots: u16,
    bits: [u32; 8],
) -> u16 {
    let mut h = MAGIC_V2 ^ ino;
    h = (h ^ modified).wrapping_mul(FIB_HASH);
    h = (h ^ changed).wrapping_mul(FIB_HASH);
    let f1 = size_flags as u64 | ((valid_slots as u64) << 32);
    h = (h ^ f1).wrapping_mul(FIB_HASH);
    for pair in 0..4 {
        let w = bits[pair * 2] as u64 | ((bits[pair * 2 + 1] as u64) << 32);
        h = (h ^ w).wrapping_mul(FIB_HASH);
    }
    ((h >> 48) ^ (h >> 32)) as u16
}

fn row_tag_ok(bytes: &[u8], p: usize) -> bool {
    if p + ROW_V2 > bytes.len() {
        return false;
    }
    let ino = load_u64(bytes, p);
    let m = load_u64(bytes, p + 8);
    let c = load_u64(bytes, p + 16);
    let sf = load_u32(bytes, p + 24);
    let vt = load_u32(bytes, p + 28);
    let vs = (vt & 0xFFFF) as u16;
    let tag = (vt >> 16) as u16;
    let bits = [
        load_u32(bytes, p + 32),
        load_u32(bytes, p + 36),
        load_u32(bytes, p + 40),
        load_u32(bytes, p + 44),
        load_u32(bytes, p + 48),
        load_u32(bytes, p + 52),
        load_u32(bytes, p + 56),
        load_u32(bytes, p + 60),
    ];
    tag == compute_row_tag(ino, m, c, sf, vs, bits)
}

fn compute_dir_tag(
    ino: u64,
    mtime: u64,
    ctime: u64,
    dig_sig: u64,
    n_subs: u32,
    n_files: u32,
    names_len: u32,
    payload: &[u8],
) -> u32 {
    let mut h = (MAGIC_V2 ^ ino).wrapping_mul(FIB_HASH);
    h = (h ^ mtime).wrapping_mul(FIB_HASH);
    h = (h ^ ctime).wrapping_mul(FIB_HASH);
    h = (h ^ dig_sig).wrapping_mul(FIB_HASH);
    let meta = n_subs as u64 | ((n_files as u64) << 24) | ((names_len as u64) << 48);
    h = (h ^ meta).wrapping_mul(FIB_HASH);
    let ph = xxh64(payload, h);
    ((ph >> 32) ^ ph) as u32
}

fn push_row(
    dst: &mut Vec<u8>,
    ino: u64,
    modified: u64,
    changed: u64,
    size_flags: u32,
    valid_slots: u16,
    bits: [u32; 8],
) {
    let tag = compute_row_tag(ino, modified, changed, size_flags, valid_slots, bits);
    push_u64(dst, ino);
    push_u64(dst, modified);
    push_u64(dst, changed);
    push_u32(dst, size_flags);
    dst.extend_from_slice(&valid_slots.to_le_bytes());
    dst.extend_from_slice(&tag.to_le_bytes());
    for b in bits {
        push_u32(dst, b);
    }
}

fn next_pow2_min(n: usize) -> usize {
    let mut cap = 16usize;
    while cap < n {
        cap *= 2;
    }
    cap
}

fn load_u32(b: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}
fn load_u64(b: &[u8], p: usize) -> u64 {
    u64::from_le_bytes(b[p..p + 8].try_into().unwrap())
}
fn push_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn push_u64(b: &mut Vec<u8>, v: u64) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn os_bytes(name: &std::ffi::OsString) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().into_owned().into_bytes()
    }
}

fn os_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Public-domain XXH64, matching Blood `std.hash.xxh64`.
fn xxh64(input: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;
    let mut i = 0usize;
    let mut h;
    if input.len() >= 32 {
        let mut v1 = seed.wrapping_add(P1).wrapping_add(P2);
        let mut v2 = seed.wrapping_add(P2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(P1);
        while i + 32 <= input.len() {
            v1 = xx_round(v1, load_u64(input, i));
            v2 = xx_round(v2, load_u64(input, i + 8));
            v3 = xx_round(v3, load_u64(input, i + 16));
            v4 = xx_round(v4, load_u64(input, i + 24));
            i += 32;
        }
        h = v1.rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        h = xx_merge(h, v1);
        h = xx_merge(h, v2);
        h = xx_merge(h, v3);
        h = xx_merge(h, v4);
    } else {
        h = seed.wrapping_add(P5);
    }
    h = h.wrapping_add(input.len() as u64);
    while i + 8 <= input.len() {
        let k = xx_round(0, load_u64(input, i));
        h ^= k;
        h = h.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        i += 8;
    }
    if i + 4 <= input.len() {
        h ^= (load_u32(input, i) as u64).wrapping_mul(P1);
        h = h.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        i += 4;
    }
    while i < input.len() {
        h ^= (input[i] as u64).wrapping_mul(P5);
        h = h.rotate_left(11).wrapping_mul(P1);
        i += 1;
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^= h >> 32;
    h
}

fn xx_round(acc: u64, input: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    acc.wrapping_add(input.wrapping_mul(P2))
        .rotate_left(31)
        .wrapping_mul(P1)
}

fn xx_merge(mut acc: u64, v: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    acc ^= xx_round(0, v);
    acc.wrapping_mul(P1).wrapping_add(P4)
}

const BYTE_FREQ: [u16; 256] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 114, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1175, 3, 640, 6, 2, 2, 7, 6, 61, 61, 30, 5, 255, 101, 155, 78,
    163, 128, 151, 84, 89, 74, 107, 62, 66, 62, 253, 15, 10, 36, 18, 10,
    2, 13, 16, 15, 10, 16, 21, 5, 4, 22, 1, 4, 10, 8, 23, 28,
    11, 1, 14, 22, 31, 7, 8, 5, 1, 1, 15, 15, 5, 15, 1, 69,
    141, 399, 124, 228, 240, 660, 116, 101, 150, 278, 8, 45, 256, 144, 277, 320,
    172, 16, 325, 481, 490, 177, 89, 68, 26, 75, 4, 50, 24, 50, 1, 1,
    2, 1, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 4, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use crate::matcher::Matcher;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch() -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("bgrep-cache-{n}"));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn cache_skip_is_sound_and_writes_snapshot() {
        let root = scratch();
        let cache_dir = root.join("cache");
        fs::create_dir_all(&cache_dir).unwrap();
        std::env::set_var("BGREP_CACHE_DIR", &cache_dir);
        let hit = root.join("hit.txt");
        let miss = root.join("miss.txt");
        fs::write(&hit, b"hello needle world\n").unwrap();
        fs::write(&miss, b"zzzzzzzzzzzzzzzz\n").unwrap();
        // Files written "now" are inside the racy window, so wait past the next second.
        std::thread::sleep(std::time::Duration::from_millis(1100));

        let mut cli = Cli::default();
        cli.pattern = "needle".into();
        cli.fixed = true;
        cli.cache = true;
        cli.paths = vec![root.to_string_lossy().into_owned()];
        let matcher = Matcher::new(&cli).unwrap();
        begin(&cli, &matcher, &cli.paths);
        remember(&hit, b"hello needle world\n", true);
        remember(&miss, b"zzzzzzzzzzzzzzzz\n", true);
        finish();

        let snaps: Vec<_> = fs::read_dir(&cache_dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("bin"))
            .collect();
        assert!(!snaps.is_empty(), "cache should write a TFRGBGC2 snapshot");
        let bytes = fs::read(&snaps[0]).unwrap();
        assert_eq!(&bytes[0..8], &MAGIC_V2.to_le_bytes());

        begin(&cli, &matcher, &cli.paths);
        assert!(!may_skip(&hit, matcher.hints(), true), "possible match must not be skipped");
        // miss may or may not skip depending on inode/racy checks; if it skips, the file
        // truly lacks the needle trigrams.
        if may_skip(&miss, matcher.hints(), true) {
            let body = fs::read(&miss).unwrap();
            assert!(!body.windows(6).any(|w| w == b"needle"));
        }
        finish();

        // After an in-place edit that inserts the needle, the old row must not skip.
        fs::write(&miss, b"now has needle here\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        begin(&cli, &matcher, &cli.paths);
        assert!(
            !may_skip(&miss, matcher.hints(), true),
            "edited file must be searched"
        );
        finish();
        let _ = fs::remove_dir_all(&root);
        std::env::remove_var("BGREP_CACHE_DIR");
    }
}
