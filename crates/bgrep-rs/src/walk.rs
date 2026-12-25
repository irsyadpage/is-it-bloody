//! Directory walking and the path names printed in search output.
//!
//! `--sort path` lists each directory in file-name order, matching ripgrep.
//! Unsorted walks may visit files in any order; the benchmark sorts those
//! lines before comparing stdout.

use std::fs;
use std::path::{Path, PathBuf};

use crate::cli::{Cli, SortMode};

#[derive(Clone, Debug)]
pub struct SearchPath {
    pub fs_path: PathBuf,
    pub display: String,
}

#[derive(Clone, Debug)]
pub struct GlobFilter {
    pub negated: bool,
    pub pattern: String,
}

impl GlobFilter {
    pub fn parse(raw: &str) -> Self {
        if let Some(rest) = raw.strip_prefix('!') {
            Self {
                negated: true,
                pattern: rest.to_string(),
            }
        } else {
            Self {
                negated: false,
                pattern: raw.to_string(),
            }
        }
    }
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
            if cli.threads > 1 && cli.sort != SortMode::Path {
                walk_dir_parallel(path, &display_path(raw), cli, &mut files)?;
            } else {
                walk_dir(path, &display_path(raw), cli, &mut files)?;
            }
        } else {
            return Err(format!("{raw}: not a file or directory"));
        }
    }
    Ok(files)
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
        out.push('/');
        out.push_str(name);
    }
}

pub struct ListedEntry {
    pub name: std::ffi::OsString,
    pub is_dir: bool,
    pub is_file: bool,
}

pub fn list_dir_sorted(dir: &Path, cli: &Cli) -> Result<Vec<ListedEntry>, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut children: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    children.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut out = Vec::with_capacity(children.len());
    for entry in children {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !cli.hidden && name_str.starts_with('.') {
            continue;
        }
        let ty = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", dir.join(&name).display()))?;
        out.push(ListedEntry {
            name,
            is_dir: ty.is_dir(),
            is_file: ty.is_file(),
        });
    }
    Ok(out)
}

fn walk_dir_parallel(
    dir: &Path,
    display: &str,
    cli: &Cli,
    out: &mut Vec<SearchPath>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut dirs = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !cli.hidden && name_str.starts_with('.') {
            continue;
        }
        let child_display = if display.is_empty() || display == "." {
            name_str.to_string()
        } else {
            format!("{display}/{name_str}")
        };
        let path = entry.path();
        let ty = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if ty.is_dir() {
            dirs.push((path, child_display));
        } else if ty.is_file() && file_allowed(&path, &child_display, cli) {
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
                    let _ = walk_dir(&dirs[i].0, &dirs[i].1, &cli, &mut local);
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

fn walk_dir(dir: &Path, display: &str, cli: &Cli, out: &mut Vec<SearchPath>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut children: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    if cli.sort == SortMode::Path {
        children.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    }
    for entry in children {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !cli.hidden && name_str.starts_with('.') {
            continue;
        }
        let child_display = if display.is_empty() || display == "." {
            name_str.to_string()
        } else {
            format!("{display}/{name_str}")
        };
        let path = entry.path();
        let ty = entry
            .file_type()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if ty.is_dir() {
            walk_dir(&path, &child_display, cli, out)?;
        } else if ty.is_file() && file_allowed(&path, &child_display, cli) {
            out.push(SearchPath {
                fs_path: path,
                display: child_display,
            });
        }
    }
    Ok(())
}

pub fn file_allowed(path: &Path, display: &str, cli: &Cli) -> bool {
    if !cli.types.is_empty() && !type_matches(path, &cli.types) {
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
        if glob_match(&g.pattern, display) {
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
    if pat[0] == b'?' {
        return text[0] != b'/' && glob_inner(&pat[1..], &text[1..]);
    }
    pat[0] == text[0] && glob_inner(&pat[1..], &text[1..])
}

fn type_matches(path: &Path, types: &[String]) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    types.iter().any(|t| match t.as_str() {
        "blood" => ext == "blood",
        "md" | "markdown" => ext == "md" || ext == "markdown",
        "txt" => ext == "txt",
        "json" => ext == "json",
        "log" => ext == "log",
        "rust" | "rs" => ext == "rs",
        other => ext == other,
    })
}

pub fn display_path(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        raw.to_string()
    } else {
        trimmed.replace('\\', "/")
    }
}
