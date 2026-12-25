//! Directory walking and the path names printed in search output.
//!
//! `--sort path` lists each directory in file-name order, matching ripgrep.
//! Unsorted walks may visit files in any order; the benchmark sorts those
//! lines before comparing stdout.

use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{Cli, Mode, SortMode};

/// Blood `PAR_BATCH_FILES`: unsorted parallel walks group 64 files per work item.
pub const PAR_BATCH_FILES: usize = 64;
/// Blood `SORT_BATCH_FILES`: `--sort path` groups 16 files so the frontier can advance.
pub const SORT_BATCH_FILES: usize = 16;
/// Blood `PAR_ZIP_BATCH_FILES`: compressed files fan out two at a time.
pub const PAR_ZIP_BATCH_FILES: usize = 2;
/// Blood reorder soft cap (192 KiB).
pub const REORDER_SOFT_CAP: usize = 196_608;
/// Blood reorder hard cap (384 KiB).
pub const REORDER_HARD_CAP: usize = 393_216;
const FLAT_PAR_MAX_FILES: usize = 64;
const FLAT_STRIPE_MIN: u64 = 16_777_216;
const FLAT_STRIPE_BYTES: u64 = 8_388_608;

pub fn walk_batch_files(cli: &Cli, sorted: bool) -> usize {
    if cli.search_zip {
        PAR_ZIP_BATCH_FILES
    } else if sorted {
        SORT_BATCH_FILES
    } else {
        PAR_BATCH_FILES
    }
}

pub fn flat_dir_wants_par(dir: &Path, entries: &[ListedEntry], cli: &Cli) -> bool {
    let files: Vec<_> = entries.iter().filter(|e| e.is_file).collect();
    if files.len() <= 1 || files.len() > FLAT_PAR_MAX_FILES || cli.mode == Mode::Files {
        return false;
    }
    if entries.iter().any(|e| e.is_dir) {
        return false;
    }
    let mut total = 0u64;
    let mut max_sz = 0u64;
    for entry in &files {
        let sz = fs::metadata(dir.join(&entry.name)).map(|m| m.len()).unwrap_or(0);
        let capped = sz.min(1_048_576);
        if capped > max_sz {
            max_sz = capped;
        }
        total += capped;
        if total >= 1_048_576 && total.saturating_sub(max_sz) >= 262_144 {
            return true;
        }
    }
    false
}

pub fn flat_stripe_eligible(cli: &Cli, workers: usize, n_files: usize, line_number: bool) -> bool {
    if workers < 2 || n_files < 2 || n_files > FLAT_PAR_MAX_FILES {
        return false;
    }
    if cli.search_zip
        || cli.multiline
        || cli.null_data
        || cli.passthru
        || cli.json
        || cli.stats
        || cli.follow
        || cli.one_file_system
        || cli.invert
        || cli.only_matching
        || cli.quiet
        || cli.max_count.is_some()
    {
        return false;
    }
    if cli.mode == Mode::Count {
        return true;
    }
    cli.mode == Mode::Lines && !line_number && cli.replace.is_none() && !cli.color_enabled()
}

pub fn plan_flat_stripes(dir: &Path, entries: &[ListedEntry]) -> Option<Vec<(usize, u64, u64)>> {
    let mut sizes = Vec::new();
    let mut max_sz = 0u64;
    let mut files = 0usize;
    for (i, entry) in entries.iter().enumerate() {
        if !entry.is_file {
            return None;
        }
        let sz = fs::metadata(dir.join(&entry.name)).map(|m| m.len()).unwrap_or(0);
        sizes.push((i, sz));
        files += 1;
        if sz > max_sz {
            max_sz = sz;
        }
    }
    if files < 2 || max_sz < FLAT_STRIPE_MIN {
        return None;
    }
    let mut stripes = Vec::new();
    for (i, sz) in sizes {
        if sz <= FLAT_STRIPE_BYTES {
            stripes.push((i, 0, sz));
            continue;
        }
        let mut cur = 0u64;
        while sz - cur > FLAT_STRIPE_BYTES {
            let target = cur + FLAT_STRIPE_BYTES;
            let cut = align_stripe_cut(&dir.join(&entries[i].name), target, sz)?;
            stripes.push((i, cur, cut));
            cur = cut;
        }
        if cur < sz {
            stripes.push((i, cur, sz));
        }
        if stripes.len() > 512 {
            return None;
        }
    }
    if stripes.len() <= 1 {
        None
    } else {
        Some(stripes)
    }
}

fn align_stripe_cut(path: &Path, target: u64, size: u64) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(target)).ok()?;
    let mut buf = vec![0u8; 4096];
    let mut off = target;
    let limit = (target + 4_194_304).min(size);
    while off < limit {
        let want = ((limit - off) as usize).min(buf.len());
        let n = file.read(&mut buf[..want]).ok()?;
        if n == 0 {
            return Some(size);
        }
        if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
            return Some(off + i as u64 + 1);
        }
        off += n as u64;
    }
    None
}
use crate::dirent::{self, Dirent};
use crate::ignore::skip_walk_entry_hidden;

#[derive(Clone, Debug)]
pub struct SearchPath {
    pub fs_path: PathBuf,
    pub display: String,
    pub walked: bool,
}

#[derive(Clone, Debug)]
pub struct GlobFilter {
    pub negated: bool,
    pub pattern: String,
    pub case_insensitive: bool,
}

impl GlobFilter {
    pub fn parse(raw: &str, case_insensitive: bool) -> Self {
        if let Some(rest) = raw.strip_prefix('!') {
            Self {
                negated: true,
                pattern: rest.to_string(),
                case_insensitive,
            }
        } else {
            Self {
                negated: false,
                pattern: raw.to_string(),
                case_insensitive,
            }
        }
    }
}

pub fn glob_match_pub(pattern: &str, path: &str) -> bool {
    glob_match(pattern, path)
}

thread_local! {
    static FOLLOWED: std::cell::RefCell<std::collections::HashSet<(u64, u64)>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

fn remember_dir(path: &Path) -> bool {
    let Some(id) = dir_identity(path) else {
        return true;
    };
    FOLLOWED.with(|set| set.borrow_mut().insert(id))
}

pub fn collect_files(paths: &[String], cli: &Cli) -> Result<Vec<SearchPath>, String> {
    FOLLOWED.with(|set| set.borrow_mut().clear());
    let mut files = Vec::new();
    for raw in paths {
        let path = Path::new(raw);
        if raw == "-" {
            files.push(SearchPath {
                fs_path: PathBuf::from("-"),
                display: "<stdin>".to_string(),
                walked: false,
            });
            continue;
        }
        let meta = fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if file_allowed(path, raw, cli) {
                files.push(SearchPath {
                    fs_path: path.to_path_buf(),
                    display: display_path(raw),
                    walked: false,
                });
            }
        } else if meta.is_dir() {
            if cli.follow {
                let _ = remember_dir(path);
            }
            // `--sort path` is DFS with each directory listing sorted by file name,
            // matching `rg --sort path`. A parallel collect would scramble that order.
            if cli.threads > 1 && !cli.sort.is_path() && !cli.sort.is_time() {
                walk_dir_parallel(path, &display_path(raw), cli, 0, &mut files)?;
            } else {
                walk_dir(path, &display_path(raw), cli, 0, &mut files)?;
            }
        } else {
            return Err(format!("{raw}: not a file or directory"));
        }
    }
    if cli.sort.is_time() {
        sort_by_time(&mut files, cli.sort);
    } else if cli.sort == SortMode::PathRev {
        files.sort_by(|a, b| b.display.cmp(&a.display));
    }
    Ok(files)
}

fn sort_by_time(files: &mut [SearchPath], sort: SortMode) {
    files.sort_by(|a, b| {
        let ta = file_time(&a.fs_path, sort);
        let tb = file_time(&b.fs_path, sort);
        let ord = ta.cmp(&tb).then_with(|| a.display.cmp(&b.display));
        if sort.reverse() {
            ord.reverse()
        } else {
            ord
        }
    });
}

fn file_time(path: &Path, sort: SortMode) -> u64 {
    let Ok(meta) = fs::metadata(path) else {
        return 0;
    };
    let t = match sort {
        SortMode::Accessed | SortMode::AccessedRev => meta.accessed().ok(),
        SortMode::Created | SortMode::CreatedRev => meta.created().ok(),
        _ => meta.modified().ok(),
    };
    t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn child_display(display: &str, name: &str) -> String {
    let mut out = String::new();
    fill_child_display(&mut out, display, name);
    out
}

pub fn fill_child_display(out: &mut String, display: &str, name: &str) {
    out.clear();
    if display.is_empty() || display == "." {
        out.push_str(name);
    } else {
        out.push_str(display);
        out.push(std::path::MAIN_SEPARATOR);
        out.push_str(name);
    }
}

pub struct ListedEntry {
    pub name: std::ffi::OsString,
    pub is_dir: bool,
    pub is_file: bool,
}

pub fn list_dir_sorted(dir: &Path, cli: &Cli) -> Result<Vec<ListedEntry>, String> {
    list_dir_sorted_at(dir, cli, 0)
}

pub fn list_dir_sorted_at(dir: &Path, cli: &Cli, depth: usize) -> Result<Vec<ListedEntry>, String> {
    let mut children = list_dir_raw(dir, cli)?;
    children.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = Vec::with_capacity(children.len());
    for entry in children {
        if skip_walk_entry_hidden(dir, &entry.name, entry.is_dir, cli, entry.hidden) {
            continue;
        }
        if entry.is_dir && !should_enter_dir(dir, &entry.name, depth + 1, cli) {
            continue;
        }
        out.push(ListedEntry {
            name: entry.name,
            is_dir: entry.is_dir,
            is_file: entry.is_file,
        });
    }
    Ok(out)
}

pub fn list_dir_raw(dir: &Path, cli: &Cli) -> Result<Vec<Dirent>, String> {
    if crate::cache::enabled(cli.cache) {
        if let Some(snap) = crate::cache::probe_dir_snap(dir) {
            let mut out = Vec::new();
            for name in snap.dirs {
                let hidden = name.to_string_lossy().starts_with('.');
                out.push(Dirent {
                    name,
                    is_dir: true,
                    is_file: false,
                    is_symlink: false,
                    hidden,
                    file_id: 0,
                });
            }
            for name in snap.files {
                let hidden = name.to_string_lossy().starts_with('.');
                out.push(Dirent {
                    name,
                    is_dir: false,
                    is_file: true,
                    is_symlink: false,
                    hidden,
                    file_id: 0,
                });
            }
            return Ok(out);
        }
    }
    let entries = dirent::read_dir_entries(dir, cli.follow).map_err(|e| format!("{}: {e}", dir.display()))?;
    if crate::cache::enabled(cli.cache) {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for e in &entries {
            if skip_walk_entry_hidden(dir, &e.name, e.is_dir, cli, e.hidden) {
                continue;
            }
            if e.is_dir {
                dirs.push(e.name.clone());
            } else if e.is_file {
                files.push(e.name.clone());
            }
        }
        crate::cache::record_dir_snap(dir, &dirs, &files);
    }
    Ok(entries)
}

pub fn crosses_fs(parent: &Path, child: &Path) -> bool {
    match (dir_identity(parent), dir_identity(child)) {
        (Some((a, _)), Some((b, _))) => a != b,
        _ => false,
    }
}

pub fn dir_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).ok()?;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        crate::winfs::volume_and_index(path).ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

pub fn should_enter_dir(parent: &Path, name: &std::ffi::OsStr, depth: usize, cli: &Cli) -> bool {
    if cli.max_depth.map(|m| depth >= m).unwrap_or(false) {
        return false;
    }
    if cli.one_file_system && crosses_fs(parent, &parent.join(name)) {
        return false;
    }
    true
}

fn walk_dir_parallel(
    dir: &Path,
    display: &str,
    cli: &Cli,
    depth: usize,
    out: &mut Vec<SearchPath>,
) -> Result<(), String> {
    let entries = list_dir_raw(dir, cli)?;
    let mut dirs = Vec::new();
    for entry in entries {
        let name = entry.name;
        let name_str = name.to_string_lossy();
        let path = dir.join(&name);
        let is_dir = entry.is_dir;
        let is_file = entry.is_file;
        if skip_walk_entry_hidden(dir, &name, is_dir, cli, entry.hidden) {
            continue;
        }
        let child_display = child_display(display, &name_str);
        if is_dir {
            if should_enter_dir(dir, &name, depth + 1, cli)
                && (!cli.follow || remember_dir(&path))
            {
                dirs.push((path, child_display));
            }
        } else if is_file && file_allowed(&path, &child_display, cli) {
            out.push(SearchPath {
                fs_path: path,
                display: child_display,
                walked: true,
            });
        }
    }
    if dirs.is_empty() {
        return Ok(());
    }
    let n = cli.threads.max(1).min(dirs.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let dirs = std::sync::Arc::new(dirs);
    let cli = cli.clone();
    let chunks: Vec<std::sync::Mutex<Vec<SearchPath>>> =
        (0..n).map(|_| std::sync::Mutex::new(Vec::new())).collect();
    std::thread::scope(|scope| {
        for slot in 0..n {
            let next = &next;
            let dirs = std::sync::Arc::clone(&dirs);
            let cli = cli.clone();
            let chunks = &chunks;
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= dirs.len() {
                        break;
                    }
                    let mut local = Vec::new();
                    let _ = walk_dir(&dirs[i].0, &dirs[i].1, &cli, depth + 1, &mut local);
                    chunks[slot].lock().unwrap().extend(local);
                }
            });
        }
    });
    for chunk in chunks {
        out.extend(chunk.into_inner().unwrap());
    }
    Ok(())
}

fn walk_dir(
    dir: &Path,
    display: &str,
    cli: &Cli,
    depth: usize,
    out: &mut Vec<SearchPath>,
) -> Result<(), String> {
    let mut children = list_dir_raw(dir, cli)?;
    if cli.sort.is_path() {
        children.sort_by(|a, b| a.name.cmp(&b.name));
        if cli.sort.reverse() {
            children.reverse();
        }
    }
    for entry in children {
        let name = entry.name;
        let name_str = name.to_string_lossy();
        let path = dir.join(&name);
        let is_dir = entry.is_dir;
        let is_file = entry.is_file;
        if skip_walk_entry_hidden(dir, &name, is_dir, cli, entry.hidden) {
            continue;
        }
        let child_display = child_display(display, &name_str);
        if is_dir {
            if should_enter_dir(dir, &name, depth + 1, cli)
                && (!cli.follow || remember_dir(&path))
            {
                walk_dir(&path, &child_display, cli, depth + 1, out)?;
            }
        } else if is_file && file_allowed(&path, &child_display, cli) {
            out.push(SearchPath {
                fs_path: path,
                display: child_display,
                walked: true,
            });
        }
    }
    Ok(())
}

pub fn file_allowed(path: &Path, display: &str, cli: &Cli) -> bool {
    if let Some(max) = cli.max_filesize {
        if let Ok(meta) = fs::metadata(path) {
            if meta.len() > max {
                return false;
            }
        }
    }
    if !cli.type_table.matches(path, &cli.types, &cli.types_not) {
        return false;
    }
    glob_allows(display, &cli.globs)
}

fn glob_allows(display: &str, globs: &[GlobFilter]) -> bool {
    if globs.is_empty() {
        return true;
    }
    let mut included = globs.iter().all(|g| g.negated);
    for g in globs {
        let hit = if g.case_insensitive {
            glob_match(&g.pattern.to_ascii_lowercase(), &display.to_ascii_lowercase())
        } else {
            glob_match(&g.pattern, display)
        };
        if hit {
            included = !g.negated;
        }
    }
    included
}

fn glob_match(pattern: &str, path: &str) -> bool {
    glob_match_bytes(pattern.as_bytes(), path.as_bytes())
}

fn glob_match_bytes(pat: &[u8], text: &[u8]) -> bool {
    glob_inner(pat, text)
}

fn glob_inner(pat: &[u8], text: &[u8]) -> bool {
    if pat.is_empty() {
        return text.is_empty();
    }
    if pat[0] == b'*' {
        if pat.len() >= 2 && pat[1] == b'*' {
            let rest = if pat.len() >= 3 && pat[2] == b'/' {
                &pat[3..]
            } else {
                &pat[2..]
            };
            if glob_inner(rest, text) {
                return true;
            }
            for i in 0..text.len() {
                if glob_inner(pat, &text[i + 1..]) {
                    return true;
                }
            }
            return false;
        }
        if glob_inner(&pat[1..], text) {
            return true;
        }
        for i in 0..text.len() {
            if text[i] == b'/' {
                break;
            }
            if glob_inner(&pat[1..], &text[i + 1..]) {
                return true;
            }
        }
        return false;
    }
    if text.is_empty() {
        return false;
    }
    if pat[0] == b'[' {
        if let Some((ok, next)) = glob_class(pat, text[0]) {
            return ok && glob_inner(&pat[next..], &text[1..]);
        }
    }
    if pat[0] == b'?' {
        return text[0] != b'/' && glob_inner(&pat[1..], &text[1..]);
    }
    pat[0] == text[0] && glob_inner(&pat[1..], &text[1..])
}

fn glob_class(pat: &[u8], ch: u8) -> Option<(bool, usize)> {
    if pat.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let mut negated = false;
    if i < pat.len() && (pat[i] == b'!' || pat[i] == b'^') {
        negated = true;
        i += 1;
    }
    let mut matched = false;
    let mut any = false;
    while i < pat.len() && pat[i] != b']' {
        if i + 2 < pat.len() && pat[i + 1] == b'-' && pat[i + 2] != b']' {
            if ch >= pat[i] && ch <= pat[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if pat[i] == ch {
                matched = true;
            }
            i += 1;
        }
        any = true;
    }
    if i < pat.len() && pat[i] == b']' && any {
        Some((if negated { !matched } else { matched }, i + 1))
    } else {
        None
    }
}

pub fn display_path(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        raw.to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn listing_finds_the_same_files_as_a_recursive_read() {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgrep-walk-{n}"));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"a\n").unwrap();
        fs::write(root.join("sub").join("b.txt"), b"b\n").unwrap();
        let cli = Cli::default();
        let files = collect_files(&[root.to_string_lossy().into_owned()], &cli).unwrap();
        let mut names: Vec<_> = files.iter().map(|f| f.display.replace('\\', "/")).collect();
        names.sort();
        assert!(names.iter().any(|n| n.ends_with("a.txt")));
        assert!(names.iter().any(|n| n.ends_with("sub/b.txt") || n.ends_with("sub\\b.txt")));
        let listed = list_dir_raw(&root, &cli).unwrap();
        assert!(listed.iter().any(|e| e.name == "a.txt" && e.is_file));
        assert!(listed.iter().any(|e| e.name == "sub" && e.is_dir));
        let _ = fs::remove_dir_all(&root);
    }
}
