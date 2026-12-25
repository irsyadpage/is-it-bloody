//! Literal and regex matching for the close port.
//!
//! Plain literals use Blood's pair-probe scanner. Regex patterns compile
//! leading hints, an optional `alt_req_plan`, and a suffix check, then verify
//! candidate lines with the `regex` crate.

use regex::bytes::{Regex, RegexBuilder};

use crate::alt::AltPlan;
use crate::cli::Cli;
use crate::freq::lit_is_rarer;
use crate::literal::{make_lit_probe, LitScanProbe};
use crate::req::{
    any_has_nl, lead_literals, pick_alt_req_plan, required_literal_sets, try_build_suffix_check,
    SuffixCheck,
};

#[derive(Clone)]
pub struct Matcher {
    inner: MatcherInner,
    prefilters: Vec<Vec<u8>>,
    hint_plan: Option<AltPlan>,
    alt_req_plan: Option<AltPlan>,
    suffix_check: Option<SuffixCheck>,
    suffix_skip: usize,
}

#[derive(Clone)]
enum MatcherInner {
    Literal {
        needle: Vec<u8>,
        probe: LitScanProbe,
    },
    Regex(Regex),
    Slow {
        needle: Vec<u8>,
        ignore_case: bool,
        word: bool,
        regex: Option<Regex>,
    },
}

fn literal_inner(needle: Vec<u8>) -> MatcherInner {
    let probe = make_lit_probe(&needle);
    MatcherInner::Literal { needle, probe }
}

impl Matcher {
    pub fn new(cli: &Cli) -> Result<Self, String> {
        if !cli.word && !cli.ignore_case && (cli.fixed || is_plain_literal(&cli.pattern)) {
            return Ok(Self {
                inner: literal_inner(cli.pattern.as_bytes().to_vec()),
                prefilters: Vec::new(),
                hint_plan: None,
                alt_req_plan: None,
                suffix_check: None,
                suffix_skip: 0,
            });
        }
        if !cli.word && !cli.ignore_case && !cli.fixed {
            let regex = RegexBuilder::new(&cli.pattern)
                .multi_line(false)
                .dot_matches_new_line(false)
                .build()
                .map_err(|e| format!("invalid pattern: {e}"))?;
            let compiled = compile_regex_hints(&cli.pattern);
            return Ok(Self {
                inner: MatcherInner::Regex(regex),
                prefilters: compiled.hints,
                hint_plan: compiled.hint_plan,
                alt_req_plan: compiled.alt_req_plan,
                suffix_check: compiled.suffix_check,
                suffix_skip: compiled.suffix_skip,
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
            hint_plan: None,
            alt_req_plan: None,
            suffix_check: None,
            suffix_skip: 0,
        })
    }

    pub fn has_prefilter(&self) -> bool {
        !self.prefilters.is_empty()
    }

    pub fn hints(&self) -> &[Vec<u8>] {
        &self.prefilters
    }

    pub fn alt_req_plan(&self) -> Option<&AltPlan> {
        self.alt_req_plan.as_ref()
    }

    pub fn suffix_check(&self) -> Option<&SuffixCheck> {
        self.suffix_check.as_ref()
    }

    pub fn suffix_skip(&self) -> usize {
        self.suffix_skip
    }

    pub fn find_prefilter(&self, data: &[u8], pos: usize) -> Option<usize> {
        find_hint(data, pos, &self.prefilters, self.hint_plan.as_ref())
    }

    pub fn find_alt_req(&self, data: &[u8], pos: usize) -> Option<usize> {
        let plan = self.alt_req_plan.as_ref()?;
        plan.find_at(data, pos).map(|(s, _)| s)
    }

    pub fn literal(&self) -> Option<&[u8]> {
        match &self.inner {
            MatcherInner::Literal { needle, .. } => Some(needle),
            _ => None,
        }
    }

    pub fn literal_probe(&self) -> Option<LitScanProbe> {
        match &self.inner {
            MatcherInner::Literal { probe, .. } => Some(*probe),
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
            MatcherInner::Literal { needle, probe } => {
                needle.is_empty()
                    || crate::literal::find_lit(line, 0, needle, *probe) < line.len()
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

struct CompiledHints {
    hints: Vec<Vec<u8>>,
    hint_plan: Option<AltPlan>,
    alt_req_plan: Option<AltPlan>,
    suffix_check: Option<SuffixCheck>,
    suffix_skip: usize,
}

fn compile_regex_hints(pattern: &str) -> CompiledHints {
    let mut hints = lead_literals(pattern);
    if hints.is_empty() {
        hints = regex_prefilters(pattern);
    }
    let sets = required_literal_sets(pattern);
    if hints.is_empty() {
        // Sound inner required literals as a full-line prefilter when no lead exists.
        if let Some(best) = sets.iter().min_by_key(|s| s.len()) {
            let min_req = best.iter().map(|v| v.len()).min().unwrap_or(0);
            if min_req >= 2 && !any_has_nl(best) {
                hints = best.clone();
            }
        }
    } else if hints.len() == 1 {
        if let Some(set) = sets.iter().find(|s| s.len() == 1) {
            if set[0].len() >= 2 && lit_is_rarer(&set[0], &hints[0]) {
                hints = set.clone();
            }
        }
        // Also consider a single required run extracted by the older walker.
        let req = regex_prefilters(pattern);
        if req.len() == 1 && req[0].len() >= 2 && lit_is_rarer(&req[0], &hints[0]) {
            hints = req;
        }
    }
    let hint_plan = if hints.len() >= 2 && hints.len() <= 256 && !any_has_nl(&hints) {
        Some(AltPlan::build(hints.clone()))
    } else {
        None
    };
    let alt_req_plan = if !hints.is_empty() {
        pick_alt_req_plan(&sets, &hints)
    } else {
        None
    };
    let mut suffix_check = None;
    let mut suffix_skip = 0usize;
    if hints.len() == 1 && hints[0].len() >= 2 && hints[0].iter().all(|&b| b.is_ascii()) {
        let hlen = hints[0].len();
        if pattern.len() > hlen && pattern.as_bytes()[..hlen] == hints[0][..] {
            let body = &pattern[hlen..];
            suffix_check = try_build_suffix_check(body);
            if suffix_check.is_some() {
                suffix_skip = hlen;
            }
        }
    }
    CompiledHints {
        hints,
        hint_plan,
        alt_req_plan,
        suffix_check,
        suffix_skip,
    }
}

fn find_hint(data: &[u8], pos: usize, hints: &[Vec<u8>], plan: Option<&AltPlan>) -> Option<usize> {
    if pos >= data.len() || hints.is_empty() {
        return None;
    }
    if hints.len() == 1 {
        let needle = &hints[0];
        if needle.is_empty() {
            return None;
        }
        let probe = make_lit_probe(needle);
        let at = crate::literal::find_lit(data, pos, needle, probe);
        return if at < data.len() { Some(at) } else { None };
    }
    if let Some(plan) = plan {
        if !plan.each {
            return plan.find_at(data, pos).map(|(s, _)| s);
        }
    }
    let mut best = None;
    for pref in hints {
        if pref.is_empty() {
            continue;
        }
        let probe = make_lit_probe(pref);
        let at = crate::literal::find_lit(data, pos, pref, probe);
        if at < data.len() {
            best = Some(best.map(|b: usize| b.min(at)).unwrap_or(at));
        }
    }
    best
}

/// Fallback required-literal walk used when lead literals are empty.
const MAX_PREFILTERS: usize = 64;

fn regex_prefilters(pattern: &str) -> Vec<Vec<u8>> {
    let lead = lead_literals(pattern);
    if !lead.is_empty() {
        return lead;
    }
    let bytes = pattern.as_bytes();
    let mut best: Vec<Vec<u8>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some((set, next)) = required_set_at(bytes, i) {
            consider(&mut best, set);
            i = if next > i { next } else { i + 1 };
            continue;
        }
        if bytes[i] == b'\\' {
            i += if i + 1 < bytes.len() { 2 } else { 1 };
        } else {
            i += 1;
        }
    }
    best
}

fn required_set_at(bytes: &[u8], start: usize) -> Option<(Vec<Vec<u8>>, usize)> {
    if start >= bytes.len() {
        return None;
    }
    let b = bytes[start];
    if b != b'\\' && b != b'(' && b != b'[' && is_meta(b) {
        return None;
    }
    let mut i = start;
    let mut set: Vec<Vec<u8>> = vec![Vec::new()];
    let mut progressed = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if i + 1 >= bytes.len() {
                break;
            }
            let lit = bytes[i + 1];
            if optional_quant(bytes, i + 2) {
                break;
            }
            for cand in &mut set {
                cand.push(lit);
            }
            i += 2;
            progressed = true;
            continue;
        }
        if !is_meta(bytes[i]) {
            let lit_start = i;
            while i < bytes.len() && !is_meta(bytes[i]) {
                i += 1;
            }
            let mut lit_end = i;
            let optional_last = lit_end > lit_start && optional_quant(bytes, i);
            if optional_last {
                lit_end -= 1;
            }
            if lit_end > lit_start {
                let piece = &bytes[lit_start..lit_end];
                for cand in &mut set {
                    cand.extend_from_slice(piece);
                }
                progressed = true;
            }
            if optional_last {
                break;
            }
            continue;
        }
        if bytes[i] == b'[' {
            if optional_quant_after_atom(bytes, i, true) {
                break;
            }
            let Some((class, next)) = small_class(bytes, i) else {
                break;
            };
            let Some(expanded) = expand_class(&set, &class) else {
                break;
            };
            set = expanded;
            i = next;
            progressed = true;
            continue;
        }
        if bytes[i] == b'(' {
            if optional_quant_after_atom(bytes, i, false) {
                break;
            }
            let Some((alts, next)) = small_alt(bytes, i) else {
                break;
            };
            let Some(expanded) = expand_alts(&set, &alts) else {
                break;
            };
            set = expanded;
            i = next;
            progressed = true;
            continue;
        }
        break;
    }
    if !progressed {
        return None;
    }
    set.retain(|v| v.len() >= 2);
    if set.is_empty() {
        None
    } else {
        Some((set, i))
    }
}

fn expand_class(set: &[Vec<u8>], class: &[u8]) -> Option<Vec<Vec<u8>>> {
    if class.is_empty() || set.len().saturating_mul(class.len()) > MAX_PREFILTERS {
        return None;
    }
    let mut out = Vec::with_capacity(set.len() * class.len());
    for prefix in set {
        for &b in class {
            let mut cand = prefix.clone();
            cand.push(b);
            out.push(cand);
        }
    }
    Some(out)
}

fn expand_alts(set: &[Vec<u8>], alts: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    if alts.is_empty() || set.len().saturating_mul(alts.len()) > MAX_PREFILTERS {
        return None;
    }
    let mut out = Vec::with_capacity(set.len() * alts.len());
    for prefix in set {
        for alt in alts {
            let mut cand = prefix.clone();
            cand.extend_from_slice(alt);
            out.push(cand);
        }
    }
    Some(out)
}

fn optional_quant(bytes: &[u8], i: usize) -> bool {
    if i >= bytes.len() {
        return false;
    }
    match bytes[i] {
        b'?' | b'*' => true,
        b'{' => {
            i + 1 < bytes.len()
                && bytes[i + 1] == b'0'
                && (i + 2 >= bytes.len() || bytes[i + 2] == b'}' || bytes[i + 2] == b',')
        }
        _ => false,
    }
}

fn optional_quant_after_atom(bytes: &[u8], start: usize, class: bool) -> bool {
    let end = if class {
        match small_class(bytes, start) {
            Some((_, next)) => next,
            None => return false,
        }
    } else {
        match skip_group(bytes, start) {
            Some(next) => next,
            None => return false,
        }
    };
    optional_quant(bytes, end)
}

fn skip_group(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'(' {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += if i + 1 < bytes.len() { 2 } else { 1 },
            b'[' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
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
                if arms.iter().any(|a| a.is_empty()) || arms.len() < 2 || arms.len() > MAX_PREFILTERS
                {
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
                if optional_quant(bytes, next) {
                    return None;
                }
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
                if optional_quant(bytes, i + 1) {
                    return None;
                }
                arms.last_mut()?.push(b);
                i += 1;
            }
        }
        if arms.len() > MAX_PREFILTERS {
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

#[cfg(test)]
mod tests {
    use super::regex_prefilters;

    fn as_strings(set: Vec<Vec<u8>>) -> Vec<String> {
        set.into_iter()
            .map(|v| String::from_utf8(v).expect("ascii prefilter"))
            .collect()
    }

    #[test]
    fn benchmark_regex_expands_svc_group() {
        let got = as_strings(regex_prefilters(
            r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}",
        ));
        let expect: Vec<String> = (0..=15).map(|n| format!("svc-{n:02}")).collect();
        assert_eq!(got, expect);
        assert_ne!(got, vec!["svc-".to_string()]);
    }

    #[test]
    fn benchmark_regex_secondary_plan_is_ms8_ms9() {
        let cli = crate::cli::Cli {
            pattern: r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}".to_string(),
            paths: Vec::new(),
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
            globs: Vec::new(),
            types: Vec::new(),
            help: false,
            version: false,
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        let hints: Vec<String> = m
            .hints()
            .iter()
            .map(|v| String::from_utf8(v.clone()).unwrap())
            .collect();
        let expect: Vec<String> = (0..=15).map(|n| format!("svc-{n:02}")).collect();
        assert_eq!(hints, expect);
        let plan = m.alt_req_plan().expect("alt_req_plan");
        let arms: Vec<String> = plan
            .needles
            .iter()
            .map(|v| String::from_utf8(v.clone()).unwrap())
            .collect();
        assert_eq!(arms, vec!["ms=8".to_string(), "ms=9".to_string()]);
    }

    #[test]
    fn literal_prefix_concatenates_small_class() {
        let got = as_strings(regex_prefilters(r"svc-[01][0-9].*ms=[89][0-9]{2}"));
        let expect: Vec<String> = (0..=19).map(|n| format!("svc-{n:02}")).collect();
        assert_eq!(got, expect);
    }

    #[test]
    fn optional_suffix_is_not_required() {
        let got = as_strings(regex_prefilters(r"https?://"));
        assert_eq!(got, vec!["http".to_string()]);
    }
}
