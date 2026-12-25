//! Directory walking and the path names printed in search output.
//!
//! `--sort path` lists each directory in file-name order, matching ripgrep.
//! Unsorted walks may visit files in any order; the benchmark sorts those
//! lines before comparing stdout.

use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{Cli, SortMode};
use crate::dirent::{self, Dirent};
use crate::ignore::skip_walk_entry;

#[derive(Clone, Debug)]
pub struct SearchPath {
    pub fs_path: PathBuf,
    pub display: String,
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

pub fn collect_files(paths: &[String], cli: &Cli) -> Result<Vec<SearchPath>, String> {
    let mut files = Vec::new();
    for raw in paths {
        let path = Path::new(raw);
        let meta = fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if file_allowed(path, raw, cli) {
                files.push(SearchPath {
                    fs_path: path.to_path_buf(),
                    display: display_path(raw),
                });
            }
        } else if meta.is_dir() {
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
        if skip_walk_entry(dir, &entry.name, entry.is_dir, cli) {
            continue;
        }
        if entry.is_dir && cli.max_depth.map(|m| depth >= m).unwrap_or(false) {
            continue;
        }
        if entry.is_dir && cli.one_file_system && crosses_fs(dir, &dir.join(&entry.name)) {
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
                out.push(Dirent {
                    name,
                    is_dir: true,
                    is_file: false,
                    is_symlink: false,
                });
            }
            for name in snap.files {
                out.push(Dirent {
                    name,
                    is_dir: false,
                    is_file: true,
                    is_symlink: false,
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
            if skip_walk_entry(dir, &e.name, e.is_dir, cli) {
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

fn crosses_fs(parent: &Path, child: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(a) = fs::metadata(parent) else {
            return false;
        };
        let Ok(b) = fs::metadata(child) else {
            return false;
        };
        a.dev() != b.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = (parent, child);
        false
    }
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
        if skip_walk_entry(dir, &name, is_dir, cli) {
            continue;
        }
        let child_display = child_display(display, &name_str);
        if is_dir {
            if cli.one_file_system && crosses_fs(dir, &path) {
                continue;
            }
            if cli.max_depth.map(|m| depth < m).unwrap_or(true) {
                dirs.push((path, child_display));
            }
        } else if is_file && file_allowed(&path, &child_display, cli) {
            out.push(SearchPath {
                fs_path: path,
                display: child_display,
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
        if skip_walk_entry(dir, &name, is_dir, cli) {
            continue;
        }
        let child_display = child_display(display, &name_str);
        if is_dir {
            if cli.one_file_system && crosses_fs(dir, &path) {
                continue;
            }
            if cli.max_depth.map(|m| depth < m).unwrap_or(true) {
                walk_dir(&path, &child_display, cli, depth + 1, out)?;
            }
        } else if is_file && file_allowed(&path, &child_display, cli) {
            out.push(SearchPath {
                fs_path: path,
                display: child_display,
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
