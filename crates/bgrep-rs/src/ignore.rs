//! Hierarchical ignore filtering, matching ripgrep defaults.
//!
//! `.ignore` / `.rgignore` apply in every walk. `.gitignore`, `.git/info/exclude`,
//! and the global gitignore apply when a `.git` entry is found at the search
//! root or an ancestor, which is the same `--require-git` default `rg` uses.
//! `--no-ignore` turns the ignore stack off. Explicit file arguments are still
//! searched.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::cli::Cli;

#[derive(Clone, Debug)]
struct Rule {
    negated: bool,
    dir_only: bool,
    anchored: bool,
    pattern: Vec<u8>,
    case_insensitive: bool,
}

#[derive(Clone, Debug, Default)]
struct DirRules {
    ignore: Vec<Rule>,
    gitignore: Vec<Rule>,
    exclude: Vec<Rule>,
}

static CACHE: Mutex<Option<HashMap<PathBuf, DirRules>>> = Mutex::new(None);
static GIT_CACHE: Mutex<Option<HashMap<PathBuf, Option<PathBuf>>>> = Mutex::new(None);
static PLAIN_CACHE: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);
static NO_GIT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
static GLOBAL_RULES: Mutex<Option<Vec<Rule>>> = Mutex::new(None);
static GLOBAL_READY: AtomicBool = AtomicBool::new(false);
static GLOBAL_EMPTY: AtomicBool = AtomicBool::new(true);

thread_local! {
    static PLAIN_TL: RefCell<HashMap<PathBuf, bool>> = RefCell::new(HashMap::new());
    static LAST_PLAIN: RefCell<Option<(PathBuf, bool)>> = const { RefCell::new(None) };
}

#[allow(dead_code)]
pub fn skip_walk_entry(parent: &Path, name: &OsStr, is_dir: bool, cli: &Cli) -> bool {
    skip_walk_entry_hidden(parent, name, is_dir, cli, name.to_string_lossy().starts_with('.'))
}

pub fn skip_walk_entry_hidden(
    parent: &Path,
    name: &OsStr,
    is_dir: bool,
    cli: &Cli,
    hidden: bool,
) -> bool {
    let path = parent.join(name);
    let whitelisted = !is_dir && crate::walk::glob_whitelists(&path, cli);
    if !cli.hidden && hidden && !whitelisted {
        return true;
    }
    if whitelisted {
        return false;
    }
    if !cli.ignore_files.is_empty() && extra_ignore_hit(&path, is_dir, cli) {
        return true;
    }
    if cli.no_ignore {
        return false;
    }
    if directory_has_no_ignore_rules(parent, cli) {
        return false;
    }
    is_ignored(&parent.join(name), is_dir, cli)
}

pub fn extra_ignore_hit(path: &Path, is_dir: bool, cli: &Cli) -> bool {
    if cli.no_ignore || cli.no_ignore_files || cli.ignore_files.is_empty() {
        return false;
    }
    let rel = path_to_unix_bytes(path);
    let mut ignored = false;
    for file in &cli.ignore_files {
        for rule in read_rules(Path::new(file), cli.ignore_file_case_insensitive) {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(&rule, &rel) {
                ignored = !rule.negated;
            }
        }
    }
    ignored
}

fn is_ignored(path: &Path, is_dir: bool, cli: &Cli) -> bool {
    if let Some(parent) = path.parent() {
        if directory_has_no_ignore_rules(parent, cli) {
            return false;
        }
    }
    let git_root = git_root(path);
    let in_repo = git_root.is_some() || cli.no_require_git;
    let apply_git = in_repo && !cli.no_ignore_vcs;
    let mut layers: Vec<(PathBuf, DirRules)> = Vec::new();
    let mut current = path.parent();
    while let Some(dir) = current {
        layers.push((dir.to_path_buf(), load_dir_rules(dir, cli)));
        if cli.no_ignore_parent {
            break;
        }
        current = dir.parent();
        if dir.parent().is_none() {
            break;
        }
    }
    layers.reverse();
    let mut ignored = false;
    if apply_git && !cli.no_ignore_global {
            let rel = path
            .file_name()
            .map(os_bytes)
            .unwrap_or_default();
        let full = path_to_unix_bytes(path);
        for rule in global_rules() {
            if rule.dir_only && !is_dir {
                continue;
            }
            if rule_matches(&rule, &rel) || rule_matches(&rule, &full) {
                ignored = !rule.negated;
            }
        }
    }
    if apply_git && !cli.no_ignore_exclude {
        if let Some(root) = &git_root {
            let rules = load_dir_rules(root, cli);
            let rel = match path.strip_prefix(root) {
                Ok(rel) => path_to_unix_bytes(rel),
                Err(_) => path_to_unix_bytes(path),
            };
            for rule in &rules.exclude {
                if rule.dir_only && !is_dir {
                    continue;
                }
                if rule_matches(rule, &rel) {
                    ignored = !rule.negated;
                }
            }
        }
    }
    for (base, rules) in layers {
        let rel = match path.strip_prefix(&base) {
            Ok(rel) => rel,
            Err(_) => continue,
        };
        let rel_unix = path_to_unix_bytes(rel);
        if rel_unix.is_empty() {
            continue;
        }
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
        if !cli.no_ignore_dot {
            for rule in &rules.ignore {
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

pub fn directory_has_no_ignore_rules(dir: &Path, cli: &Cli) -> bool {
    if let Some(hit) = LAST_PLAIN.with(|last| {
        last.borrow()
            .as_ref()
            .and_then(|(cached, plain)| (cached.as_path() == dir).then_some(*plain))
    }) {
        return hit && global_allows_plain(cli);
    }
    if let Some(hit) = PLAIN_TL.with(|cache| cache.borrow().get(dir).copied()) {
        LAST_PLAIN.with(|last| {
            *last.borrow_mut() = Some((dir.to_path_buf(), hit));
        });
        return hit && global_allows_plain(cli);
    }
    {
        let cache = PLAIN_CACHE.lock().unwrap();
        if let Some(map) = cache.as_ref() {
            if let Some(hit) = map.get(dir) {
                PLAIN_TL.with(|tl| {
                    tl.borrow_mut().insert(dir.to_path_buf(), *hit);
                });
                LAST_PLAIN.with(|last| {
                    *last.borrow_mut() = Some((dir.to_path_buf(), *hit));
                });
                return *hit && global_allows_plain(cli);
            }
        }
    }
    let mut current = Some(dir.to_path_buf());
    let mut plain = global_allows_plain(cli);
    while let Some(item) = current {
        let rules = load_dir_rules(&item, cli);
        if (!cli.no_ignore_dot && !rules.ignore.is_empty())
            || (!cli.no_ignore_vcs && (!rules.gitignore.is_empty() || !rules.exclude.is_empty()))
        {
            plain = false;
            break;
        }
        current = item.parent().map(Path::to_path_buf);
    }
    let mut cache = PLAIN_CACHE.lock().unwrap();
    cache
        .get_or_insert_with(HashMap::new)
        .insert(dir.to_path_buf(), plain);
    PLAIN_TL.with(|tl| {
        tl.borrow_mut().insert(dir.to_path_buf(), plain);
    });
    LAST_PLAIN.with(|last| {
        *last.borrow_mut() = Some((dir.to_path_buf(), plain));
    });
    plain
}

fn global_allows_plain(cli: &Cli) -> bool {
    cli.no_ignore_global || cli.no_ignore_vcs || global_rules_empty()
}

fn global_rules_empty() -> bool {
    if GLOBAL_READY.load(Ordering::Relaxed) {
        return GLOBAL_EMPTY.load(Ordering::Relaxed);
    }
    global_rules().is_empty()
}

/// Record a directory listing so missing ignore files are not opened later.
pub fn note_listing<'a>(dir: &Path, names: impl IntoIterator<Item = &'a OsStr>) {
    let mut has_rules = false;
    let mut has_git = false;
    for name in names {
        if name == ".ignore" || name == ".rgignore" || name == ".gitignore" {
            has_rules = true;
        } else if name == ".git" {
            has_git = true;
        }
    }
    if !has_rules && !has_git {
        let mut cache = CACHE.lock().unwrap();
        cache
            .get_or_insert_with(HashMap::new)
            .entry(dir.to_path_buf())
            .or_insert_with(DirRules::default);
    }
    if !has_git {
        let mut cache = NO_GIT.lock().unwrap();
        cache
            .get_or_insert_with(HashSet::new)
            .insert(dir.to_path_buf());
    }
}

fn known_no_git(dir: &Path) -> bool {
    NO_GIT
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|set| set.contains(dir))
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
        if !known_no_git(&dir) && dir.join(".git").exists() {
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

fn load_dir_rules(dir: &Path, cli: &Cli) -> DirRules {
    let key = dir.to_path_buf();
    {
        let cache = CACHE.lock().unwrap();
        if let Some(map) = cache.as_ref() {
            if let Some(hit) = map.get(&key) {
                return hit.clone();
            }
        }
    }
    let ci = cli.ignore_file_case_insensitive;
    let loaded = DirRules {
        ignore: read_rules(&dir.join(".ignore"), ci)
            .into_iter()
            .chain(read_rules(&dir.join(".rgignore"), ci))
            .collect(),
        gitignore: read_rules(&dir.join(".gitignore"), ci),
        exclude: read_git_exclude(dir, ci),
    };
    let mut cache = CACHE.lock().unwrap();
    cache
        .get_or_insert_with(HashMap::new)
        .insert(key, loaded.clone());
    loaded
}

fn read_git_exclude(dir: &Path, ci: bool) -> Vec<Rule> {
    let git = dir.join(".git");
    if git.is_dir() {
        return read_rules(&git.join("info").join("exclude"), ci);
    }
    if git.is_file() {
        if let Ok(text) = fs::read_to_string(&git) {
            for line in text.lines() {
                if let Some(rest) = line.strip_prefix("gitdir:") {
                    let gitdir = PathBuf::from(rest.trim());
                    let resolved = if gitdir.is_absolute() {
                        gitdir
                    } else {
                        dir.join(gitdir)
                    };
                    let common = resolved.join("commondir");
                    let exclude_root = if common.is_file() {
                        if let Ok(rel) = fs::read_to_string(&common) {
                            let p = PathBuf::from(rel.trim());
                            if p.is_absolute() {
                                p
                            } else {
                                resolved.join(p)
                            }
                        } else {
                            resolved.clone()
                        }
                    } else {
                        resolved
                    };
                    return read_rules(&exclude_root.join("info").join("exclude"), ci);
                }
            }
        }
    }
    Vec::new()
}

fn global_rules() -> Vec<Rule> {
    {
        let cache = GLOBAL_RULES.lock().unwrap();
        if let Some(rules) = cache.as_ref() {
            GLOBAL_EMPTY.store(rules.is_empty(), Ordering::Relaxed);
            GLOBAL_READY.store(true, Ordering::Relaxed);
            return rules.clone();
        }
    }
    let rules = resolve_global_ignore()
        .map(|p| read_rules(&p, false))
        .unwrap_or_default();
    GLOBAL_EMPTY.store(rules.is_empty(), Ordering::Relaxed);
    GLOBAL_READY.store(true, Ordering::Relaxed);
    *GLOBAL_RULES.lock().unwrap() = Some(rules.clone());
    rules
}

fn resolve_global_ignore() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(home) = home.as_ref() {
        let gitconfig = home.join(".gitconfig");
        if let Ok(text) = fs::read_to_string(&gitconfig) {
            if let Some(excl) = parse_gitconfig_excludes(&text, home) {
                return Some(excl);
            }
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg).join("git").join("ignore"));
    }
    home.map(|h| h.join(".config").join("git").join("ignore"))
}

fn parse_gitconfig_excludes(text: &str, home: &Path) -> Option<PathBuf> {
    let mut in_core = false;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            in_core = line.to_ascii_lowercase().starts_with("[core]");
            continue;
        }
        if !in_core {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("excludesfile") {
            let value = rest.trim_start_matches([' ', '=', '\t']).trim();
            let original = line[line.len() - value.len()..].trim().trim_matches('"');
            if original.is_empty() {
                continue;
            }
            let path = if let Some(stripped) = original.strip_prefix("~/") {
                home.join(stripped)
            } else {
                PathBuf::from(original)
            };
            found = Some(path);
        }
    }
    found
}

fn read_rules(path: &Path, case_insensitive: bool) -> Vec<Rule> {
    let Ok(mut bytes) = fs::read(path) else {
        return Vec::new();
    };
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    let mut rules = Vec::new();
    for raw in bytes.split(|&b| b == b'\n') {
        for expanded in expand_braces_bytes(raw) {
            if let Some(mut rule) = parse_rule_bytes(&expanded) {
                rule.case_insensitive = case_insensitive;
                rules.push(rule);
            }
        }
    }
    rules
}

fn expand_braces_bytes(raw: &[u8]) -> Vec<Vec<u8>> {
    let Some(start) = raw.iter().position(|&b| b == b'{') else {
        return vec![raw.to_vec()];
    };
    let Some(end_rel) = raw[start + 1..].iter().position(|&b| b == b'}') else {
        return vec![raw.to_vec()];
    };
    let end = start + 1 + end_rel;
    let inner = &raw[start + 1..end];
    if !inner.contains(&b',') {
        return vec![raw.to_vec()];
    }
    let mut out = Vec::new();
    for alt in inner.split(|&b| b == b',') {
        let mut next = Vec::new();
        next.extend_from_slice(&raw[..start]);
        next.extend_from_slice(alt);
        next.extend_from_slice(&raw[end + 1..]);
        out.extend(expand_braces_bytes(&next));
    }
    out
}

fn trim_ignore_bytes(raw: &[u8]) -> &[u8] {
    let mut line = raw;
    if line.ends_with(&[b'\r']) {
        line = &line[..line.len() - 1];
    }
    let mut end = line.len();
    while end > 0 && line[end - 1] == b' ' {
        let mut bs = 0usize;
        let mut i = end - 1;
        while i > 0 && line[i - 1] == b'\\' {
            bs += 1;
            i -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

fn parse_rule_bytes(raw: &[u8]) -> Option<Rule> {
    let mut line = trim_ignore_bytes(raw);
    if line.is_empty() || line[0] == b'#' {
        return None;
    }
    if line.starts_with(b"\\#") {
        let mut owned = vec![b'#'];
        owned.extend_from_slice(&line[2..]);
        return Some(finish_rule_bytes(false, &owned));
    }
    let mut negated = false;
    if line[0] == b'!' {
        negated = true;
        line = &line[1..];
    } else if line.starts_with(b"\\!") {
        return Some(finish_rule_bytes(false, &line[1..]));
    }
    if line.is_empty() {
        return None;
    }
    Some(finish_rule_bytes(negated, line))
}

fn finish_rule(negated: bool, line: &str) -> Rule {
    finish_rule_bytes(negated, line.as_bytes())
}

fn finish_rule_bytes(negated: bool, mut line: &[u8]) -> Rule {
    let dir_only = line.ends_with(b"/");
    if dir_only {
        line = &line[..line.len() - 1];
    }
    let anchored = line.starts_with(b"/") || line.contains(&b'/');
    let pattern = if line.starts_with(b"/") {
        line[1..].to_vec()
    } else {
        line.to_vec()
    };
    Rule {
        negated,
        dir_only,
        anchored,
        pattern,
        case_insensitive: false,
    }
}

fn rule_matches(rule: &Rule, rel_unix: &[u8]) -> bool {
    if rule.pattern.is_empty() {
        return false;
    }
    let (pat, text) = if rule.case_insensitive {
        (
            rule.pattern.iter().map(|b| b.to_ascii_lowercase()).collect::<Vec<_>>(),
            rel_unix.iter().map(|b| b.to_ascii_lowercase()).collect::<Vec<_>>(),
        )
    } else {
        (rule.pattern.clone(), rel_unix.to_vec())
    };
    if rule.anchored {
        glob_inner(&pat, &text)
    } else {
        text.split(|&b| b == b'/')
            .any(|part| glob_inner(&pat, part))
            || glob_inner(&pat, &text)
    }
}

fn os_bytes(name: &std::ffi::OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        name.to_string_lossy().as_bytes().to_vec()
    }
}

fn path_to_unix_bytes(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, c) in path.components().enumerate() {
        if i > 0 {
            out.push(b'/');
        }
        out.extend(os_bytes(c.as_os_str()));
    }
    out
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
    if pat[0] == b'[' {
        if let Some((ok, next)) = class_match(pat, text[0]) {
            return ok && glob_inner(&pat[next..], &text[1..]);
        }
    }
    if pat[0] == b'?' {
        return text[0] != b'/' && glob_inner(&pat[1..], &text[1..]);
    }
    if pat[0] == b'\\' && pat.len() >= 2 {
        let lit = pat[1];
        return lit == text[0] && glob_inner(&pat[2..], &text[1..]);
    }
    if pat[0] == b'\\' && pat.len() == 1 {
        return false;
    }
    pat[0] == text[0] && glob_inner(&pat[1..], &text[1..])
}

fn class_match(pat: &[u8], ch: u8) -> Option<(bool, usize)> {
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
    if i < pat.len() && pat[i] == b']' {
        matched = ch == b']';
        any = true;
        i += 1;
    }
    while i < pat.len() && pat[i] != b']' {
        let (cur, consumed) = if pat[i] == b'\\' && i + 1 < pat.len() {
            (pat[i + 1], 2)
        } else {
            (pat[i], 1)
        };
        if i + consumed + 1 < pat.len() && pat[i + consumed] == b'-' && pat[i + consumed + 1] != b']'
        {
            let (hi, hi_n) = if pat[i + consumed + 1] == b'\\' && i + consumed + 2 < pat.len() {
                (pat[i + consumed + 2], 2)
            } else {
                (pat[i + consumed + 1], 1)
            };
            if ch >= cur && ch <= hi {
                matched = true;
            }
            i += consumed + 1 + hi_n;
        } else {
            if cur == ch {
                matched = true;
            }
            i += consumed;
        }
        any = true;
    }
    if i < pat.len() && pat[i] == b']' && any {
        Some((if negated { !matched } else { matched }, i + 1))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{finish_rule, glob_path, rule_matches};

    #[test]
    fn basename_star_matches_nested_file() {
        let rule = finish_rule(false, "*.log");
        assert!(rule_matches(&rule, b"d00/file_000.log"));
        assert!(!rule_matches(&rule, b"d00/file_000.txt"));
    }

    #[test]
    fn anchored_pattern_stays_at_root() {
        let rule = finish_rule(false, "/target");
        assert!(rule_matches(&rule, b"target"));
        assert!(!rule_matches(&rule, b"src/target"));
    }

    #[test]
    fn globstar_crosses_directories() {
        assert!(glob_path("foo/**/bar", "foo/a/b/bar"));
    }

    #[test]
    fn ignore_file_skips_matching_child() {
        let dir = std::env::temp_dir().join(format!(
            "bgrep-rs-ignore-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".ignore"), "*.log\n").unwrap();
        std::fs::write(dir.join("keep.txt"), "x").unwrap();
        std::fs::write(dir.join("skip.log"), "x").unwrap();
        let cli = crate::cli::Cli {
            pattern: "x".into(),
            ..crate::cli::Cli::default()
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

    #[test]
    fn git_info_exclude_skips_matching_child() {
        let dir = std::env::temp_dir().join(format!(
            "bgrep-rs-exclude-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git").join("info")).unwrap();
        std::fs::write(dir.join(".git").join("info").join("exclude"), "*.excl\n").unwrap();
        std::fs::write(dir.join("keep.txt"), "x").unwrap();
        std::fs::write(dir.join("skip.excl"), "x").unwrap();
        let cli = crate::cli::Cli {
            pattern: "x".into(),
            ..crate::cli::Cli::default()
        };
        assert!(!super::skip_walk_entry(
            &dir,
            std::ffi::OsStr::new("keep.txt"),
            false,
            &cli
        ));
        assert!(super::skip_walk_entry(
            &dir,
            std::ffi::OsStr::new("skip.excl"),
            false,
            &cli
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gitignore_escape_keeps_literal_star() {
        let rule = super::parse_rule_bytes(br"foo\*bar").expect("escaped star");
        assert!(rule_matches(&rule, b"foo*bar"));
        assert!(!rule_matches(&rule, b"fooXbar"));
        let hashed = super::parse_rule_bytes(br"\#keep").expect("escaped hash");
        assert!(rule_matches(&hashed, b"#keep"));
    }
}
