//! Directory walking and the path names printed in search output.
//!
//! `--sort path` lists each directory in file-name order, matching ripgrep.
//! Unsorted walks may visit files in any order; the benchmark sorts those
//! lines before comparing stdout. Ignore rules follow ripgrep defaults.

use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{Cli, SortMode};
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
    pub hidden: bool,
}

pub fn list_dir_sorted(dir: &Path, cli: &Cli) -> Result<Vec<ListedEntry>, String> {
    list_dir_sorted_at(dir, cli, 0)
}

pub fn list_dir_sorted_at(dir: &Path, cli: &Cli, depth: usize) -> Result<Vec<ListedEntry>, String> {
    let mut children = list_dir_raw(dir, cli)?;
    children.sort_by(|a, b| a.name.cmp(&b.name));
    if cli.sort.reverse() && cli.sort.is_path() {
        children.reverse();
    }
    let mut out = Vec::with_capacity(children.len());
    for entry in children {
        if skip_walk_entry_hidden(dir, &entry.name, entry.is_dir, cli, entry.hidden) {
            continue;
        }
        if entry.is_dir && !should_enter_dir(dir, &entry.name, depth + 1, cli) {
            continue;
        }
        out.push(entry);
    }
    Ok(out)
}

pub fn list_dir_raw(dir: &Path, cli: &Cli) -> Result<Vec<ListedEntry>, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        let path = dir.join(&name);
        let hidden = is_hidden(&path, &name);
        let (is_dir, is_file) = classify(&path, cli.follow)?;
        out.push(ListedEntry {
            name,
            is_dir,
            is_file,
            hidden,
        });
    }
    Ok(out)
}

fn classify(path: &Path, follow: bool) -> Result<(bool, bool), String> {
    let meta = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(|e| format!("{}: {e}", path.display()))?;
    if follow {
        Ok((meta.is_dir(), meta.is_file()))
    } else {
        let ty = meta.file_type();
        Ok((ty.is_dir(), ty.is_file()))
    }
}

fn is_hidden(path: &Path, name: &std::ffi::OsStr) -> bool {
    if name.to_string_lossy().starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(meta) = fs::symlink_metadata(path) {
            return meta.file_attributes() & 0x2 != 0;
        }
    }
    let _ = path;
    false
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
        windows_identity(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

#[cfg(windows)]
fn windows_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct WinByHandleFileInformation {
        file_attributes: u32,
        creation: FileTime,
        access: FileTime,
        write: FileTime,
        volume_serial: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }
    extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            info: *mut WinByHandleFileInformation,
        ) -> i32;
    }

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x0200_0000)
        .open(path)
        .ok()?;
    let mut info = WinByHandleFileInformation {
        file_attributes: 0,
        creation: FileTime { low: 0, high: 0 },
        access: FileTime { low: 0, high: 0 },
        write: FileTime { low: 0, high: 0 },
        volume_serial: 0,
        size_high: 0,
        size_low: 0,
        links: 0,
        file_index_high: 0,
        file_index_low: 0,
    };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return None;
    }
    Some((
        info.volume_serial as u64,
        ((info.file_index_high as u64) << 32) | info.file_index_low as u64,
    ))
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
        if skip_walk_entry_hidden(dir, &name, entry.is_dir, cli, entry.hidden) {
            continue;
        }
        let child_display = child_display(display, &name_str);
        if entry.is_dir {
            if should_enter_dir(dir, &name, depth + 1, cli) && (!cli.follow || remember_dir(&path)) {
                dirs.push((path, child_display));
            }
        } else if entry.is_file && file_allowed(&path, &child_display, cli) {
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
        if skip_walk_entry_hidden(dir, &name, entry.is_dir, cli, entry.hidden) {
            continue;
        }
        let child_display = child_display(display, &name_str);
        if entry.is_dir {
            if should_enter_dir(dir, &name, depth + 1, cli) && (!cli.follow || remember_dir(&path)) {
                walk_dir(&path, &child_display, cli, depth + 1, out)?;
            }
        } else if entry.is_file && file_allowed(&path, &child_display, cli) {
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
    glob_allows(display, path, &cli.globs)
}

fn glob_allows(display: &str, path: &Path, globs: &[GlobFilter]) -> bool {
    if globs.is_empty() {
        return true;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let mut included = globs.iter().all(|g| g.negated);
    for g in globs {
        let hit = glob_hit(g, display, &name);
        if hit {
            included = !g.negated;
        }
    }
    included
}

fn glob_hit(g: &GlobFilter, display: &str, name: &str) -> bool {
    let (pat, text_display, text_name) = if g.case_insensitive {
        (
            g.pattern.to_ascii_lowercase(),
            display.to_ascii_lowercase(),
            name.to_ascii_lowercase(),
        )
    } else {
        (g.pattern.clone(), display.to_string(), name.to_string())
    };
    let text_display = text_display.replace('\\', "/");
    let pat = pat.replace('\\', "/");
    glob_match(&pat, &text_display) || glob_match(&pat, &text_name)
}

fn glob_match(pattern: &str, path: &str) -> bool {
    glob_inner(pattern.as_bytes(), path.as_bytes())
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
