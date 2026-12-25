//! Literal and regex matching for the close port.
//!
//! Plain literals take a fast path, matching Blood `bgrep`'s literal scanner
//! with Rust `memchr`. Other patterns use the `regex` crate, plus a required
//! substring prefilter, which is the same strategy as Blood's regex hints.

use regex::bytes::{Regex, RegexBuilder};

use crate::cli::Cli;

#[derive(Clone)]
pub struct Matcher {
    inner: MatcherInner,
    prefilters: Vec<Vec<u8>>,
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
            });
        }
        if !cli.word && !cli.ignore_case && !cli.fixed {
            let regex = RegexBuilder::new(&cli.pattern)
                .multi_line(false)
                .dot_matches_new_line(false)
                .build()
                .map_err(|e| format!("invalid pattern: {e}"))?;
            return Ok(Self {
                inner: MatcherInner::Regex(regex),
                prefilters: regex_prefilters(&cli.pattern),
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
        })
    }

    pub fn prefilters(&self) -> &[Vec<u8>] {
        &self.prefilters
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

fn regex_prefilters(pattern: &str) -> Vec<Vec<u8>> {
    let bytes = pattern.as_bytes();
    let mut best: Vec<Vec<u8>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if is_meta(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !is_meta(bytes[i]) {
            i += 1;
        }
        let lit = &bytes[start..i];
        if lit.len() < 3 {
            continue;
        }
        if i < bytes.len() && bytes[i] == b'[' {
            if let Some(class) = small_class(bytes, i) {
                let mut expanded = Vec::new();
                for b in class.0 {
                    let mut p = lit.to_vec();
                    p.push(b);
                    expanded.push(p);
                }
                if best.is_empty()
                    || expanded.first().map(|v| v.len()).unwrap_or(0) >= best[0].len()
                {
                    best = expanded;
                }
                i = class.1;
                continue;
            }
        }
        if best.is_empty() || lit.len() > best[0].len() {
            best = vec![lit.to_vec()];
        }
    }
    best
}

fn small_class(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let mut i = start + 1;
    let mut out = Vec::new();
    while i < bytes.len() && bytes[i] != b']' {
        if i + 2 < bytes.len() && bytes[i + 1] == b'-' && bytes[i + 2] != b']' {
            let a = bytes[i];
            let b = bytes[i + 2];
            if a <= b && (b - a) <= 8 {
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
        if out.len() > 8 {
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
    !pattern.bytes().any(|b| {
        matches!(
            b,
            b'\\' | b'.' | b'+' | b'*' | b'?' | b'(' | b')' | b'|' | b'[' | b']' | b'{' | b'}' | b'^' | b'$'
        )
    })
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
