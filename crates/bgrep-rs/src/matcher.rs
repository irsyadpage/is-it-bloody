//! Literal and regex matching for the fast implementation.
//!
//! Plain literals take a memchr path. Other patterns use the `regex` crate.
//! `-P` / `--engine pcre2` / `--auto-hybrid-regex` use `fancy-regex` for
//! lookaround and backreferences. This crate does not copy Blood's DFA,
//! Teddy, or SIMD matcher.

use fancy_regex::Regex as FancyRegex;
use regex::bytes::{Regex, RegexBuilder};

use crate::cli::{Cli, EngineKind};
use crate::color::regex_escape;

#[derive(Clone, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub caps: Vec<Option<(usize, usize)>>,
    pub names: Vec<(String, usize)>,
}

#[derive(Clone)]
pub struct Matcher {
    inner: MatcherInner,
    prefilters: Vec<Vec<u8>>,
    invert: bool,
    max_count: Option<u64>,
}

#[derive(Clone)]
enum MatcherInner {
    Literal { needle: Vec<u8> },
    EmptyWord { unicode: bool },
    Regex(Regex),
    Fancy(FancyRegex),
}

impl Matcher {
    pub fn new(cli: &Cli) -> Result<Self, String> {
        let ignore_case = effective_ignore_case(cli);
        let mut pattern = cli.pattern.clone();
        if cli.fixed {
            pattern = regex_escape(&pattern);
        }
        if cli.word && cli.pattern.is_empty() && !cli.fixed {
            return Ok(Self {
                inner: MatcherInner::EmptyWord {
                    unicode: !cli.no_unicode,
                },
                prefilters: Vec::new(),
                invert: cli.invert,
                max_count: cli.max_count,
            });
        }
        if cli.word {
            pattern = format!(r"\b(?:{pattern})\b");
        }
        if cli.line_regexp {
            pattern = format!("^(?:{pattern})$");
        }

        let use_pcre = match cli.engine {
            EngineKind::Pcre2 => true,
            EngineKind::Auto => needs_pcre(&cli.pattern) || compile_default(&pattern, cli, ignore_case).is_err(),
            EngineKind::Default => false,
        };

        if !use_pcre
            && !cli.word
            && !ignore_case
            && !cli.line_regexp
            && !cli.multiline
            && (cli.fixed || is_plain_literal(&cli.pattern))
        {
            return Ok(Self {
                inner: MatcherInner::Literal {
                    needle: cli.pattern.as_bytes().to_vec(),
                },
                prefilters: Vec::new(),
                invert: cli.invert,
                max_count: cli.max_count,
            });
        }

        if use_pcre {
            let fancy = compile_fancy(&pattern, cli, ignore_case)?;
            return Ok(Self {
                inner: MatcherInner::Fancy(fancy),
                prefilters: Vec::new(),
                invert: cli.invert,
                max_count: cli.max_count,
            });
        }

        let regex = compile_default(&pattern, cli, ignore_case)?;
        let prefilters = if !ignore_case
            && !cli.word
            && !cli.line_regexp
            && !cli.multiline
            && !pattern_sets_ignore_case(&cli.pattern)
        {
            regex_prefilters(&cli.pattern)
        } else {
            Vec::new()
        };
        Ok(Self {
            inner: MatcherInner::Regex(regex),
            prefilters,
            invert: cli.invert,
            max_count: cli.max_count,
        })
    }

    pub fn prefilters(&self) -> &[Vec<u8>] {
        if self.invert {
            &[]
        } else {
            &self.prefilters
        }
    }

    pub fn literal(&self) -> Option<&[u8]> {
        if self.invert {
            return None;
        }
        match &self.inner {
            MatcherInner::Literal { needle } => Some(needle),
            MatcherInner::EmptyWord { .. } | MatcherInner::Regex(_) | MatcherInner::Fancy(_) => None,
        }
    }

    pub fn regex(&self) -> Option<&Regex> {
        if self.invert {
            return None;
        }
        match &self.inner {
            MatcherInner::Regex(re) => Some(re),
            MatcherInner::Literal { .. } | MatcherInner::EmptyWord { .. } | MatcherInner::Fancy(_) => {
                None
            }
        }
    }

    pub fn invert(&self) -> bool {
        self.invert
    }

    pub fn max_count(&self) -> Option<u64> {
        self.max_count
    }

    pub fn is_match(&self, line: &[u8]) -> bool {
        let hit = self.is_match_raw(line);
        if self.invert {
            !hit
        } else {
            hit
        }
    }

    fn is_match_raw(&self, line: &[u8]) -> bool {
        match &self.inner {
            MatcherInner::Literal { needle } => {
                needle.is_empty() || memchr::memmem::find(line, needle).is_some()
            }
            MatcherInner::EmptyWord { unicode } => !empty_word_spans(line, *unicode).is_empty(),
            MatcherInner::Regex(re) => re.is_match(line),
            MatcherInner::Fancy(re) => {
                let text = String::from_utf8_lossy(line);
                re.is_match(&text).unwrap_or(false)
            }
        }
    }

    pub fn find_all_spans(&self, line: &[u8]) -> Vec<Span> {
        match &self.inner {
            MatcherInner::Literal { needle } => literal_spans(line, needle),
            MatcherInner::EmptyWord { unicode } => empty_word_spans(line, *unicode),
            MatcherInner::Regex(re) => regex_spans(re, line),
            MatcherInner::Fancy(re) => fancy_spans(re, line),
        }
    }

    pub fn expand_replace(&self, repl: &str, hay: &[u8], span: &Span) -> Vec<u8> {
        expand_replace(repl, hay, span)
    }
}

fn compile_default(pattern: &str, cli: &Cli, ignore_case: bool) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .case_insensitive(ignore_case)
        .multi_line(true)
        .crlf(cli.crlf)
        .dot_matches_new_line(cli.multiline && cli.multiline_dotall)
        .unicode(!cli.no_unicode)
        .build()
        .map_err(|e| format!("invalid pattern: {e}"))
}

fn compile_fancy(pattern: &str, cli: &Cli, ignore_case: bool) -> Result<FancyRegex, String> {
    let mut wrapped = pattern.to_string();
    if ignore_case {
        wrapped = format!("(?i){wrapped}");
    }
    if cli.multiline && cli.multiline_dotall {
        wrapped = format!("(?s){wrapped}");
    }
    wrapped = format!("(?m){wrapped}");
    FancyRegex::new(&wrapped).map_err(|e| format!("invalid pattern: {e}"))
}

fn needs_pcre(pattern: &str) -> bool {
    pattern.contains("(?=")
        || pattern.contains("(?!")
        || pattern.contains("(?<=")
        || pattern.contains("(?<!")
        || pattern.contains("(?P=")
        || has_backref(pattern)
}

fn has_backref(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        if b[i] == b'\\' && b[i + 1].is_ascii_digit() && b[i + 1] != b'0' {
            return true;
        }
        i += 1;
    }
    false
}

fn pattern_sets_ignore_case(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'(' && bytes[i + 1] == b'?' {
            let mut j = i + 2;
            let mut saw_i = false;
            let mut disabled = false;
            while j < bytes.len() && bytes[j] != b')' && bytes[j] != b':' {
                if bytes[j] == b'-' {
                    disabled = true;
                } else if bytes[j] == b'i' {
                    saw_i = true;
                }
                j += 1;
            }
            if saw_i && !disabled {
                return true;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    false
}

fn is_word_char(ch: char, unicode: bool) -> bool {
    if unicode {
        ch == '_' || ch.is_alphanumeric()
    } else {
        ch == '_' || ch.is_ascii_alphanumeric()
    }
}

fn empty_word_spans(line: &[u8], unicode: bool) -> Vec<Span> {
    let text = String::from_utf8_lossy(line);
    let mut chars: Vec<(usize, char)> = text.char_indices().collect();
    if text.len() != line.len() {
        chars = line
            .iter()
            .enumerate()
            .map(|(i, b)| (i, *b as char))
            .collect();
    }
    let mut out = Vec::new();
    for idx in 0..=chars.len() {
        let prev_word = idx
            .checked_sub(1)
            .and_then(|i| chars.get(i))
            .map(|(_, ch)| is_word_char(*ch, unicode))
            .unwrap_or(false);
        let next_word = chars
            .get(idx)
            .map(|(_, ch)| is_word_char(*ch, unicode))
            .unwrap_or(false);
        if !prev_word && !next_word {
            let at = chars.get(idx).map(|(i, _)| *i).unwrap_or(line.len());
            out.push(Span {
                start: at,
                end: at,
                caps: vec![Some((at, at))],
                names: Vec::new(),
            });
        }
    }
    out
}

fn effective_ignore_case(cli: &Cli) -> bool {
    if cli.case_sensitive {
        return false;
    }
    if cli.ignore_case {
        return true;
    }
    if cli.smart_case {
        return !cli.pattern.bytes().any(|b| b.is_ascii_uppercase());
    }
    false
}

fn literal_spans(line: &[u8], needle: &[u8]) -> Vec<Span> {
    let mut out = Vec::new();
    if needle.is_empty() {
        out.push(Span {
            start: 0,
            end: 0,
            caps: vec![Some((0, 0))],
            names: Vec::new(),
        });
        return out;
    }
    let mut at = 0usize;
    while at <= line.len() {
        let Some(rel) = memchr::memmem::find(&line[at..], needle) else {
            break;
        };
        let start = at + rel;
        let end = start + needle.len();
        out.push(Span {
            start,
            end,
            caps: vec![Some((start, end))],
            names: Vec::new(),
        });
        at = if end > start { end } else { start + 1 };
    }
    out
}

fn regex_spans(re: &Regex, line: &[u8]) -> Vec<Span> {
    let names: Vec<(String, usize)> = re
        .capture_names()
        .enumerate()
        .filter_map(|(i, n)| n.map(|s| (s.to_string(), i)))
        .collect();
    let mut out = Vec::new();
    for caps in re.captures_iter(line) {
        let m = caps.get(0).unwrap();
        let mut groups = Vec::new();
        for i in 0..caps.len() {
            groups.push(caps.get(i).map(|g| (g.start(), g.end())));
        }
        out.push(Span {
            start: m.start(),
            end: m.end(),
            caps: groups,
            names: names.clone(),
        });
        if m.end() == m.start() && m.end() == line.len() {
            break;
        }
    }
    out
}

fn fancy_spans(re: &FancyRegex, line: &[u8]) -> Vec<Span> {
    let text = String::from_utf8_lossy(line);
    let mut out = Vec::new();
    let mut at = 0usize;
    while at <= text.len() {
        let Ok(Some(caps)) = re.captures_from_pos(&text, at) else {
            break;
        };
        let Some(m) = caps.get(0) else {
            break;
        };
        let mut groups = Vec::new();
        for i in 0..caps.len() {
            groups.push(caps.get(i).map(|g| (g.start(), g.end())));
        }
        let start = m.start();
        let end = m.end();
        out.push(Span {
            start,
            end,
            caps: groups,
            names: Vec::new(),
        });
        at = if end > start { end } else { start + 1 };
        if at == 0 {
            break;
        }
    }
    out
}

pub fn expand_replace(repl: &str, hay: &[u8], span: &Span) -> Vec<u8> {
    let mut out = Vec::new();
    let b = repl.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' && i + 1 < b.len() {
            if b[i + 1] == b'$' {
                out.push(b'$');
                i += 2;
                continue;
            }
            if b[i + 1] == b'{' {
                if let Some(end) = b[i + 2..].iter().position(|&c| c == b'}') {
                    let name = std::str::from_utf8(&b[i + 2..i + 2 + end]).unwrap_or("");
                    if let Ok(n) = name.parse::<usize>() {
                        push_cap(&mut out, hay, span, n);
                    } else if let Some((_, id)) = span.names.iter().find(|(n, _)| n == name) {
                        push_cap(&mut out, hay, span, *id);
                    }
                    i += 3 + end;
                    continue;
                }
            }
            if b[i + 1].is_ascii_digit() {
                let mut n = 0usize;
                let mut j = i + 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    n = n * 10 + (b[j] - b'0') as usize;
                    j += 1;
                }
                push_cap(&mut out, hay, span, n);
                i = j;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn push_cap(out: &mut Vec<u8>, hay: &[u8], span: &Span, n: usize) {
    if let Some(Some((s, e))) = span.caps.get(n) {
        if *s <= *e && *e <= hay.len() {
            out.extend_from_slice(&hay[*s..*e]);
        }
    }
}

fn regex_prefilters(pattern: &str) -> Vec<Vec<u8>> {
    let alts = split_top_alternatives(pattern.as_bytes());
    if alts.len() > 1 {
        let mut out = Vec::new();
        for alt in alts {
            let part = regex_prefilters_one(alt);
            if part.is_empty() {
                return Vec::new();
            }
            out.extend(part);
        }
        return out;
    }
    regex_prefilters_one(pattern.as_bytes())
}

fn split_top_alternatives(bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0i32;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' => i = skip_class(bytes, i).unwrap_or(bytes.len()),
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'|' if depth == 0 => {
                out.push(&bytes[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    out.push(&bytes[start..]);
    out
}

fn regex_prefilters_one(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut best: Vec<Vec<u8>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            i = skip_class(bytes, i).unwrap_or(bytes.len());
            continue;
        }
        if bytes[i] == b'(' && i + 1 < bytes.len() && bytes[i + 1] == b'?' {
            i = skip_group_prefix(bytes, i);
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
        let mut lit = &bytes[start..i];
        if i < bytes.len() && matches!(bytes[i], b'?' | b'*') && !lit.is_empty() {
            lit = &lit[..lit.len() - 1];
        }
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

fn skip_group_prefix(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 2;
    if i < bytes.len() && bytes[i] == b':' {
        return i + 1;
    }
    if i < bytes.len() && (bytes[i] == b'P' || bytes[i] == b'<') {
        while i < bytes.len() && bytes[i] != b'>' && bytes[i] != b')' {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'>' {
            return i + 1;
        }
    }
    while i < bytes.len() && bytes[i] != b')' && bytes[i] != b':' {
        i += 1;
    }
    if i < bytes.len() {
        i + 1
    } else {
        i
    }
}

fn skip_class(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1i32;
    if i < bytes.len() && bytes[i] == b'^' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        i += 1;
    }
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            depth += 1;
        } else if bytes[i] == b']' {
            depth -= 1;
        }
        i += 1;
    }
    if depth == 0 {
        Some(i)
    } else {
        None
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;

    fn matcher(pattern: &str) -> Matcher {
        let cli = Cli {
            pattern: pattern.into(),
            ..Cli::default()
        };
        Matcher::new(&cli).unwrap()
    }

    #[test]
    fn invert_flips_literal_hits() {
        let cli = Cli {
            pattern: "hit".into(),
            invert: true,
            ..Cli::default()
        };
        let m = Matcher::new(&cli).unwrap();
        assert!(!m.is_match(b"hit"));
        assert!(m.is_match(b"miss"));
    }

    #[test]
    fn pcre_lookahead_compiles_and_matches() {
        let cli = Cli {
            pattern: "foo(?=bar)".into(),
            engine: crate::cli::EngineKind::Pcre2,
            ..Cli::default()
        };
        let m = Matcher::new(&cli).unwrap();
        assert!(m.is_match(b"foobar"));
        assert!(!m.is_match(b"foobaz"));
    }

    #[test]
    fn word_regexp_requires_boundaries() {
        let cli = Cli {
            pattern: "fn".into(),
            word: true,
            ..Cli::default()
        };
        let m = Matcher::new(&cli).unwrap();
        assert!(m.is_match(b"pub fn main"));
        assert!(!m.is_match(b"fname"));
    }

    #[test]
    fn published_regex_still_matches() {
        let m = matcher(r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}");
        assert!(m.is_match(b"svc-07 path ms=812"));
        assert!(!m.is_match(b"svc-20 path ms=812"));
    }

    #[test]
    fn ascii_class_matches_letter() {
        let m = matcher("[a-z]");
        assert!(m.is_match(b"b"));
        assert!(!m.is_match(b"1"));
        let parsed = crate::cli::Cli::parse(["-c", "--", "[a-z]", "cls.txt"]).unwrap();
        assert_eq!(parsed.pattern, "[a-z]");
        let m2 = Matcher::new(&parsed).unwrap();
        assert!(m2.is_match(b"b"));
        assert!(
            m2.prefilters().iter().all(|p| p != b"a-z"),
            "class text must not become a required literal: {:?}",
            m2.prefilters()
        );
        let mut out = crate::output::OutBuf::new();
        let stats = crate::search::search_buf(
            b"b\na\n1\n",
            &m2,
            crate::cli::Mode::Count,
            false,
            false,
            "cls.txt",
            &mut out,
        );
        assert_eq!(stats.count, 2);
        let nested = matcher("[a-z&&[^aeiou]]");
        assert!(nested.is_match(b"b"));
        assert!(!nested.is_match(b"a"));
    }
}
