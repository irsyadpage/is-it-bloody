//! Literal and regex matching for the close port.
//!
//! Plain literals take a fast path, matching Blood `bgrep`'s literal scanner
//! with Rust `memchr`. Other patterns use the `regex` crate, plus required
//! substrings and small class expansions as prefilters, which is the same
//! strategy as Blood's leading-literal and required-literal hints.

use aho_corasick::AhoCorasick;
use regex::bytes::{Regex, RegexBuilder};

use crate::cli::Cli;

#[derive(Clone)]
pub struct Matcher {
    inner: MatcherInner,
    prefilters: Vec<Vec<u8>>,
    ac: Option<AhoCorasick>,
}

#[derive(Clone)]
enum MatcherInner {
    Literal { needle: Vec<u8> },
    Regex(Regex),
    Slow {
        needle: Vec<u8>,
        ignore_case: bool,
        word: bool,
        regex: Option<Regex>,
    },
}

impl Matcher {
    pub fn new(cli: &Cli) -> Result<Self, String> {
        if !cli.word && !cli.ignore_case && (cli.fixed || is_plain_literal(&cli.pattern)) {
            return Ok(Self {
                inner: MatcherInner::Literal {
                    needle: cli.pattern.as_bytes().to_vec(),
                },
                prefilters: Vec::new(),
                ac: None,
            });
        }
        if !cli.word && !cli.ignore_case && !cli.fixed {
            let regex = RegexBuilder::new(&cli.pattern)
                .multi_line(false)
                .dot_matches_new_line(false)
                .build()
                .map_err(|e| format!("invalid pattern: {e}"))?;
            let prefilters = regex_prefilters(&cli.pattern);
            let ac = build_ac(&prefilters);
            return Ok(Self {
                inner: MatcherInner::Regex(regex),
                prefilters,
                ac,
            });
        }

        let mut pattern = if cli.fixed {
            regex::escape(&cli.pattern)
        } else {
            cli.pattern.clone()
        };
        if cli.word {
            pattern = format!(r"(?:^|\W)(?:{})(?:$|\W)", pattern);
        }
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(cli.ignore_case)
            .multi_line(false)
            .dot_matches_new_line(false)
            .build()
            .map_err(|e| format!("invalid pattern: {e}"))?;
        Ok(Self {
            inner: MatcherInner::Slow {
                needle: cli.pattern.as_bytes().to_vec(),
                ignore_case: cli.ignore_case,
                word: cli.word,
                regex: Some(regex),
            },
            prefilters: Vec::new(),
            ac: None,
        })
    }

    pub fn has_prefilter(&self) -> bool {
        !self.prefilters.is_empty()
    }

    pub fn find_prefilter(&self, data: &[u8], pos: usize) -> Option<usize> {
        if pos >= data.len() || self.prefilters.is_empty() {
            return None;
        }
        if let Some(ac) = self.ac.as_ref() {
            return ac.find(&data[pos..]).map(|m| pos + m.start());
        }
        find_prefilter_scan(data, pos, &self.prefilters)
    }

    pub fn literal(&self) -> Option<&[u8]> {
        match &self.inner {
            MatcherInner::Literal { needle } => Some(needle),
            _ => None,
        }
    }

    pub fn regex(&self) -> Option<&Regex> {
        match &self.inner {
            MatcherInner::Regex(re) => Some(re),
            _ => None,
        }
    }

    pub fn is_match(&self, line: &[u8]) -> bool {
        match &self.inner {
            MatcherInner::Literal { needle } => {
                needle.is_empty() || memchr::memmem::find(line, needle).is_some()
            }
            MatcherInner::Regex(re) => re.is_match(line),
            MatcherInner::Slow {
                needle,
                ignore_case,
                word,
                regex,
            } => {
                if *ignore_case || *word {
                    if let Some(re) = regex {
                        return re.is_match(line);
                    }
                    return literal_match(line, needle, *ignore_case, *word);
                }
                regex.as_ref().map(|re| re.is_match(line)).unwrap_or(false)
            }
        }
    }
}

fn build_ac(prefilters: &[Vec<u8>]) -> Option<AhoCorasick> {
    if prefilters.is_empty() {
        None
    } else {
        AhoCorasick::new(prefilters).ok()
    }
}

fn find_prefilter_scan(data: &[u8], pos: usize, prefilters: &[Vec<u8>]) -> Option<usize> {
    let mut best = None;
    for pref in prefilters {
        if pref.is_empty() {
            continue;
        }
        if let Some(rel) = memchr::memmem::find(&data[pos..], pref) {
            let at = pos + rel;
            best = Some(best.map(|b: usize| b.min(at)).unwrap_or(at));
        }
    }
    best
}

/// Extract required literals and small class/alternation expansions.
///
/// Blood compiles leading literals and AST required literals, then scans those
/// before the DFA. This port does the same job with a pattern walk: keep the
/// longest required run, expand a following small class, and expand a small
/// parenthesized alternation of literals.
fn regex_prefilters(pattern: &str) -> Vec<Vec<u8>> {
    let bytes = pattern.as_bytes();
    let mut best: Vec<Vec<u8>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += if i + 1 < bytes.len() { 2 } else { 1 };
            continue;
        }
        if bytes[i] == b'(' {
            if let Some((alts, next)) = small_alt(bytes, i) {
                consider(&mut best, alts);
                i = next;
                continue;
            }
            i += 1;
            continue;
        }
        if is_meta(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !is_meta(bytes[i]) {
            i += 1;
        }
        let lit = &bytes[start..i];
        if i < bytes.len() && bytes[i] == b'[' {
            if let Some((class, next)) = small_class(bytes, i) {
                if !lit.is_empty() {
                    let mut expanded = Vec::new();
                    for b in class {
                        let mut p = lit.to_vec();
                        p.push(b);
                        expanded.push(p);
                    }
                    consider(&mut best, expanded);
                    i = next;
                    continue;
                }
            }
        }
        if lit.len() >= 2 {
            consider(&mut best, vec![lit.to_vec()]);
        }
    }
    best
}

fn consider(best: &mut Vec<Vec<u8>>, cand: Vec<Vec<u8>>) {
    if cand.is_empty() || cand.iter().any(|v| v.len() < 2) {
        return;
    }
    let cand_min = cand.iter().map(|v| v.len()).min().unwrap_or(0);
    let best_min = best.iter().map(|v| v.len()).min().unwrap_or(0);
    if best.is_empty() || cand_min > best_min || (cand_min == best_min && cand.len() < best.len()) {
        *best = cand;
    }
}

fn small_alt(bytes: &[u8], start: usize) -> Option<(Vec<Vec<u8>>, usize)> {
    if start >= bytes.len() || bytes[start] != b'(' {
        return None;
    }
    let mut i = start + 1;
    if i + 1 < bytes.len() && bytes[i] == b'?' && bytes[i + 1] == b':' {
        i += 2;
    }
    let mut arms: Vec<Vec<u8>> = vec![Vec::new()];
    while i < bytes.len() {
        match bytes[i] {
            b')' => {
                if arms.iter().any(|a| a.len() < 2) || arms.len() < 2 || arms.len() > 16 {
                    return None;
                }
                return Some((arms, i + 1));
            }
            b'|' => {
                arms.push(Vec::new());
                i += 1;
            }
            b'[' => {
                let (class, next) = small_class(bytes, i)?;
                let prefix = arms.last().cloned().unwrap_or_default();
                arms.pop();
                for b in class {
                    let mut arm = prefix.clone();
                    arm.push(b);
                    arms.push(arm);
                }
                i = next;
            }
            b'\\' | b'(' | b'.' | b'*' | b'+' | b'?' | b'{' | b'^' | b'$' => return None,
            b => {
                arms.last_mut()?.push(b);
                i += 1;
            }
        }
        if arms.len() > 16 {
            return None;
        }
    }
    None
}

fn small_class(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let mut i = start + 1;
    if i < bytes.len() && bytes[i] == b'^' {
        return None;
    }
    let mut out = Vec::new();
    while i < bytes.len() && bytes[i] != b']' {
        if i + 2 < bytes.len() && bytes[i + 1] == b'-' && bytes[i + 2] != b']' {
            let a = bytes[i];
            let b = bytes[i + 2];
            if a <= b && (b - a) <= 16 {
                for c in a..=b {
                    out.push(c);
                }
            } else {
                return None;
            }
            i += 3;
        } else if is_meta(bytes[i]) && bytes[i] != b'-' {
            return None;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
        if out.len() > 16 {
            return None;
        }
    }
    if i < bytes.len() && bytes[i] == b']' && !out.is_empty() {
        Some((out, i + 1))
    } else {
        None
    }
}

fn is_meta(b: u8) -> bool {
    matches!(
        b,
        b'\\' | b'.' | b'+' | b'*' | b'?' | b'(' | b')' | b'|' | b'[' | b']' | b'{' | b'}' | b'^' | b'$'
    )
}

fn is_plain_literal(pattern: &str) -> bool {
    !pattern.bytes().any(is_meta)
}

fn literal_match(line: &[u8], needle: &[u8], ignore_case: bool, word: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if !ignore_case && !word {
        return memchr::memmem::find(line, needle).is_some();
    }
    let hay = if ignore_case {
        line.to_ascii_lowercase()
    } else {
        line.to_vec()
    };
    let ned = if ignore_case {
        needle.to_ascii_lowercase()
    } else {
        needle.to_vec()
    };
    let mut start = 0;
    while let Some(pos) = memchr::memmem::find(&hay[start..], &ned) {
        let at = start + pos;
        if !word || is_word_boundary(&hay, at, ned.len()) {
            return true;
        }
        start = at + 1;
        if start >= hay.len() {
            break;
        }
    }
    false
}

fn is_word_boundary(line: &[u8], at: usize, len: usize) -> bool {
    let before_ok = at == 0 || !is_word_byte(line[at - 1]);
    let end = at + len;
    let after_ok = end == line.len() || !is_word_byte(line[end]);
    before_ok && after_ok
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
