//! Hierarchical `.ignore` / `.gitignore` filtering, matching ripgrep defaults.
//!
//! `.ignore` files apply in every walk. `.gitignore` applies only when a `.git`
//! entry is found at the search root or an ancestor, which is the same
//! `--require-git` default `rg` uses. `--no-ignore` turns both off. Explicit
//! file arguments are still searched.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::cli::Cli;

#[derive(Clone, Debug)]
struct Rule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    pattern: String,
}

#[derive(Clone, Debug, Default)]
struct DirRules {
    ignore: Vec<Rule>,
    gitignore: Vec<Rule>,
}

static CACHE: Mutex<Option<HashMap<PathBuf, DirRules>>> = Mutex::new(None);
static GIT_CACHE: Mutex<Option<HashMap<PathBuf, Option<PathBuf>>>> = Mutex::new(None);
static PLAIN_CACHE: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);

pub fn skip_walk_entry(parent: &Path, name: &OsStr, is_dir: bool, cli: &Cli) -> bool {
    let name_str = name.to_string_lossy();
    if !cli.hidden && name_str.starts_with('.') {
        return true;
    }
    if cli.no_ignore {
        return false;
    }
    is_ignored(&parent.join(name), is_dir)
}

fn is_ignored(path: &Path, is_dir: bool) -> bool {
    if let Some(parent) = path.parent() {
        if directory_has_no_ignore_rules(parent) {
            return false;
        }
    }
    let git_root = git_root(path);
    let mut layers: Vec<(PathBuf, DirRules)> = Vec::new();
    let mut current = path.parent();
    while let Some(dir) = current {
        layers.push((dir.to_path_buf(), load_dir_rules(dir)));
        current = dir.parent();
        if dir.parent().is_none() {
            break;
        }
    }
    layers.reverse();
    let mut ignored = false;
    for (base, rules) in layers {
        let rel = match path.strip_prefix(&base) {
            Ok(rel) => rel,
            Err(_) => continue,
        };
        let rel_unix = path_to_unix(rel);
        if rel_unix.is_empty() {
            continue;
        }
        for rule in &rules.ignore {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(rule, &rel_unix) {
                ignored = !rule.negated;
            }
        }
        let apply_git = git_root
            .as_ref()
            .map(|root| base.starts_with(root))
            .unwrap_or(false);
        if apply_git {
            for rule in &rules.gitignore {
                if rule.dir_only && !is_dir {
                    continue;
                }
                if rule_matches(rule, &rel_unix) {
                    ignored = !rule.negated;
                }
            }
        }
    }
    ignored
}

fn directory_has_no_ignore_rules(dir: &Path) -> bool {
    {
        let cache = PLAIN_CACHE.lock().unwrap();
        if let Some(map) = cache.as_ref() {
            if let Some(hit) = map.get(dir) {
                return *hit;
            }
        }
    }
    let mut current = Some(dir.to_path_buf());
    let mut plain = true;
    while let Some(item) = current {
        let rules = load_dir_rules(&item);
        if !rules.ignore.is_empty() || !rules.gitignore.is_empty() {
            plain = false;
            break;
        }
        current = item.parent().map(Path::to_path_buf);
    }
    let mut cache = PLAIN_CACHE.lock().unwrap();
    cache
        .get_or_insert_with(HashMap::new)
        .insert(dir.to_path_buf(), plain);
    plain
}

fn git_root(path: &Path) -> Option<PathBuf> {
    let start = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    {
        let cache = GIT_CACHE.lock().unwrap();
        if let Some(map) = cache.as_ref() {
            if let Some(hit) = map.get(&start) {
                return hit.clone();
            }
        }
    }
    let mut current = Some(start.clone());
    let mut found = None;
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            found = Some(dir);
            break;
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    let mut cache = GIT_CACHE.lock().unwrap();
    cache
        .get_or_insert_with(HashMap::new)
        .insert(start, found.clone());
    found
}

fn load_dir_rules(dir: &Path) -> DirRules {
    let key = dir.to_path_buf();
    {
        let cache = CACHE.lock().unwrap();
        if let Some(map) = cache.as_ref() {
            if let Some(hit) = map.get(&key) {
                return hit.clone();
            }
        }
    }
    let loaded = DirRules {
        ignore: read_rules(&dir.join(".ignore"))
            .into_iter()
            .chain(read_rules(&dir.join(".rgignore")))
            .collect(),
        gitignore: read_rules(&dir.join(".gitignore")),
    };
    let mut cache = CACHE.lock().unwrap();
    cache
        .get_or_insert_with(HashMap::new)
        .insert(key, loaded.clone());
    loaded
}

fn read_rules(path: &Path) -> Vec<Rule> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for raw in text.lines() {
        if let Some(rule) = parse_rule(raw) {
            rules.push(rule);
        }
    }
    rules
}

fn parse_rule(raw: &str) -> Option<Rule> {
    let mut line = raw;
    if line.ends_with('\r') {
        line = &line[..line.len() - 1];
    }
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut negated = false;
    if let Some(rest) = line.strip_prefix('!') {
        negated = true;
        line = rest;
    } else if let Some(rest) = line.strip_prefix("\\!") {
        line = rest;
        return Some(finish_rule(false, line));
    }
    if line.is_empty() {
        return None;
    }
    Some(finish_rule(negated, line))
}

fn finish_rule(negated: bool, mut line: &str) -> Rule {
    let dir_only = line.ends_with('/');
    if dir_only {
        line = &line[..line.len() - 1];
    }
    let anchored = line.starts_with('/') || line.contains('/');
    let pattern = line.trim_start_matches('/').replace('\\', "/");
    Rule {
        negated,
        dir_only,
        anchored,
        pattern,
    }
}

fn rule_matches(rule: &Rule, rel_unix: &str) -> bool {
    if rule.pattern.is_empty() {
        return false;
    }
    if rule.anchored {
        glob_path(&rule.pattern, rel_unix)
    } else {
        rel_unix
            .split('/')
            .any(|part| glob_path(&rule.pattern, part))
            || glob_path(&rule.pattern, rel_unix)
    }
}

fn path_to_unix(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn glob_path(pattern: &str, text: &str) -> bool {
    glob_inner(pattern.as_bytes(), text.as_bytes())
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

#[cfg(test)]
mod tests {
    use super::{finish_rule, glob_path, rule_matches};

    #[test]
    fn basename_star_matches_nested_file() {
        let rule = finish_rule(false, "*.log");
        assert!(rule_matches(&rule, "d00/file_000.log"));
        assert!(!rule_matches(&rule, "d00/file_000.txt"));
    }

    #[test]
    fn anchored_pattern_stays_at_root() {
        let rule = finish_rule(false, "/target");
        assert!(rule_matches(&rule, "target"));
        assert!(!rule_matches(&rule, "src/target"));
    }

    #[test]
    fn globstar_crosses_directories() {
        assert!(glob_path("foo/**/bar", "foo/a/b/bar"));
    }

    #[test]
    fn ignore_file_skips_matching_child() {
        let dir = std::env::temp_dir().join(format!(
            "bgrep-rs-port-ignore-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".ignore"), "*.log\n").unwrap();
        std::fs::write(dir.join("keep.txt"), "x").unwrap();
        std::fs::write(dir.join("skip.log"), "x").unwrap();
        let cli = crate::cli::Cli {
            pattern: "x".into(),
            paths: vec![],
            mode: crate::cli::Mode::Lines,
            line_number: false,
            with_filename: None,
            quiet: false,
            fixed: false,
            ignore_case: false,
            word: false,
            threads: 1,
            sort: crate::cli::SortMode::None,
            hidden: false,
            no_ignore: false,
            globs: vec![],
            types: vec![],
            help: false,
            version: false,
        };
        assert!(!super::skip_walk_entry(
            &dir,
            std::ffi::OsStr::new("keep.txt"),
            false,
            &cli
        ));
        assert!(super::skip_walk_entry(
            &dir,
            std::ffi::OsStr::new("skip.log"),
            false,
            &cli
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
