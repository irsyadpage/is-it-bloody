//! Literal and regex matching for the close port.
//!
//! Plain literals use Blood's pair-probe scanner. Regex patterns compile
//! leading hints, an optional `alt_req_plan`, and a suffix check, then verify
//! candidate lines with the ported byte DFA, Pike/PCRE program, or anchored
//! prefix matcher.

use crate::alt::AltPlan;
use crate::color::regex_escape;
use crate::cli::{Cli, EngineKind};
use crate::freq::lit_is_rarer;
use crate::literal::{make_lit_probe, LitScanProbe};
use crate::prog::{needs_pcre, CompileOpts, Program, Span};
use crate::regex_eng::ByteMatcher;
use crate::req::{
    any_has_nl, lead_literals, pick_alt_req_plan, required_literal_sets, skip_class,
    try_build_suffix_check,
    SuffixCheck,
};
use crate::unicode::{ascii_fold_risk, find_folded};

#[derive(Clone)]
pub struct Matcher {
    inner: MatcherInner,
    prefilters: Vec<Vec<u8>>,
    hint_plan: Option<AltPlan>,
    alt_req_plan: Option<AltPlan>,
    suffix_check: Option<SuffixCheck>,
    suffix_skip: usize,
    invert: bool,
    max_count: Option<u64>,
    anchored: Option<ByteMatcher>,
    anchored_skip: usize,
    program: Option<Program>,
    fold: bool,
}

#[derive(Clone)]
enum MatcherInner {
    Literal {
        needle: Vec<u8>,
        probe: LitScanProbe,
    },
    Regex(RegexEngine),
    Slow {
        needle: Vec<u8>,
        ignore_case: bool,
        word: bool,
        regex: Option<RegexEngine>,
    },
}

#[derive(Clone)]
enum RegexEngine {
    Byte(ByteMatcher),
    Prog(Program),
}

impl RegexEngine {
    fn compile(pattern: &str, cli: &Cli, ignore_case: bool) -> Result<Self, String> {
        let pcre = match cli.engine {
            EngineKind::Pcre2 => true,
            EngineKind::Auto => needs_pcre(pattern),
            EngineKind::Default => false,
        };
        let dialect = crate::prog::Dialect::from_env();
        if dialect == crate::prog::Dialect::Default
            && !pcre
            && !ignore_case
            && !cli.multiline
            && pattern.bytes().all(|b| b < 0x80)
        {
            if let Ok(byte) = ByteMatcher::compile(pattern) {
                return Ok(Self::Byte(byte));
            }
        }
        let dialect = crate::prog::Dialect::from_env();
        let opts = CompileOpts {
            ignore_case,
            unicode: !cli.no_unicode,
            multiline: cli.multiline,
            dotall: cli.multiline && cli.multiline_dotall,
            pcre: pcre || needs_pcre(pattern),
            dialect,
        };
        Program::compile(pattern, &opts)
            .map(Self::Prog)
            .map_err(|e| format!("invalid pattern: {e}"))
    }

    fn is_match(&self, line: &[u8]) -> bool {
        match self {
            Self::Byte(m) => m.is_match_line(line),
            Self::Prog(p) => p.is_match(line),
        }
    }

    fn find_at(&self, line: &[u8], from: usize) -> Option<Span> {
        match self {
            Self::Byte(_) => {
                // Byte DFA reports existence; spans come from a left-to-right scan.
                let mut i = from;
                while i <= line.len() {
                    if self.is_match(&line[i..]) {
                        let mut end = i;
                        while end < line.len() && self.is_match(&line[i..=end]) {
                            end += 1;
                        }
                        if end == i {
                            end = (i + 1).min(line.len());
                        }
                        return Some(Span {
                            start: i,
                            end,
                            caps: vec![Some((i, end))],
                        });
                    }
                    i += 1;
                }
                None
            }
            Self::Prog(p) => p.find_at(line, from),
        }
    }

    fn uses_crate(&self) -> bool {
        false
    }

    fn program(&self) -> Option<&Program> {
        match self {
            Self::Prog(p) => Some(p),
            _ => None,
        }
    }
}

fn literal_inner(needle: Vec<u8>) -> MatcherInner {
    let probe = make_lit_probe(&needle);
    MatcherInner::Literal { needle, probe }
}

impl Matcher {
    pub fn new(cli: &Cli) -> Result<Self, String> {
        let ignore_case = effective_ignore_case(cli);
        let mut pattern = cli.pattern.clone();
        if cli.line_regexp {
            if cli.fixed {
                pattern = format!("^{}$", regex_escape(&pattern));
            } else {
                pattern = format!("^(?:{})$", pattern);
            }
        }
        if !cli.word
            && !ignore_case
            && !cli.line_regexp
            && !cli.multiline
            && cli.engine == EngineKind::Default
            && (cli.fixed || is_plain_literal(&pattern))
        {
            return Ok(Self {
                inner: literal_inner(cli.pattern.as_bytes().to_vec()),
                prefilters: Vec::new(),
                hint_plan: None,
                alt_req_plan: None,
                suffix_check: None,
                suffix_skip: 0,
                invert: cli.invert,
                max_count: cli.max_count,
                anchored: None,
                anchored_skip: 0,
                program: None,
                fold: false,
            });
        }
        if ignore_case
            && cli.fixed
            && !cli.word
            && !cli.line_regexp
            && !cli.no_unicode
            && ascii_fold_risk(cli.pattern.as_bytes())
        {
            let engine = RegexEngine::compile(&regex_escape(&cli.pattern), cli, true)?;
            return Ok(Self {
                inner: MatcherInner::Slow {
                    needle: cli.pattern.as_bytes().to_vec(),
                    ignore_case: true,
                    word: false,
                    regex: Some(engine),
                },
                prefilters: Vec::new(),
                hint_plan: None,
                alt_req_plan: None,
                suffix_check: None,
                suffix_skip: 0,
                invert: cli.invert,
                max_count: cli.max_count,
                anchored: None,
                anchored_skip: 0,
                program: None,
                fold: true,
            });
        }
        if !cli.word && (!cli.fixed || cli.line_regexp) {
            let engine = RegexEngine::compile(&pattern, cli, ignore_case)?;
            let posix = crate::prog::Dialect::from_env() != crate::prog::Dialect::Default;
            let compiled = if posix {
                // Default-dialect hint walkers misread BRE `\{m,n\}` and ERE bounds.
                CompiledHints::empty()
            } else {
                compile_regex_hints(&cli.pattern, ignore_case)
            };
            let (anchored, anchored_skip) = if posix {
                (None, 0)
            } else {
                build_anchored(&cli.pattern, &compiled.hints, ignore_case, cli)
            };
            let program = engine.program().cloned();
            return Ok(Self {
                inner: MatcherInner::Regex(engine),
                prefilters: compiled.hints,
                hint_plan: compiled.hint_plan,
                alt_req_plan: compiled.alt_req_plan,
                suffix_check: if ignore_case || posix {
                    None
                } else {
                    compiled.suffix_check
                },
                suffix_skip: compiled.suffix_skip,
                invert: cli.invert,
                max_count: cli.max_count,
                anchored,
                anchored_skip,
                program,
                fold: ignore_case,
            });
        }

        let mut slow = if cli.fixed {
            regex_escape(&cli.pattern)
        } else {
            cli.pattern.clone()
        };
        if cli.line_regexp {
            slow = format!("^(?:{})$", slow);
        }
        if cli.word {
            slow = format!(r"(?:^|\W)(?:{})(?:$|\W)", slow);
        }
        let engine = RegexEngine::compile(&slow, cli, ignore_case)?;
        let program = engine.program().cloned();
        Ok(Self {
            inner: MatcherInner::Slow {
                needle: cli.pattern.as_bytes().to_vec(),
                ignore_case,
                word: cli.word,
                regex: Some(engine),
            },
            prefilters: Vec::new(),
            hint_plan: None,
            alt_req_plan: None,
            suffix_check: None,
            suffix_skip: 0,
            invert: cli.invert,
            max_count: cli.max_count,
            anchored: None,
            anchored_skip: 0,
            program,
            fold: ignore_case,
        })
    }

    pub fn invert(&self) -> bool {
        self.invert
    }

    pub fn max_count(&self) -> Option<u64> {
        self.max_count
    }

    #[allow(dead_code)]
    pub fn uses_regex_crate(&self) -> bool {
        match &self.inner {
            MatcherInner::Regex(engine) => engine.uses_crate(),
            MatcherInner::Slow { regex, .. } => regex.as_ref().map(|e| e.uses_crate()).unwrap_or(false),
            _ => false,
        }
    }

    #[allow(dead_code)]
    pub fn hint_plan_uses_teddy(&self) -> bool {
        self.hint_plan.as_ref().map(|p| p.uses_teddy()).unwrap_or(false)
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
        find_hint(data, pos, &self.prefilters, self.hint_plan.as_ref(), self.fold)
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

    pub fn fold(&self) -> bool {
        self.fold
    }

    pub fn literal_probe(&self) -> Option<LitScanProbe> {
        match &self.inner {
            MatcherInner::Literal { probe, .. } => Some(*probe),
            _ => None,
        }
    }

    pub fn is_regex(&self) -> bool {
        matches!(self.inner, MatcherInner::Regex(_))
    }

    pub fn anchored(&self) -> Option<&ByteMatcher> {
        self.anchored.as_ref()
    }

    pub fn anchored_skip(&self) -> usize {
        self.anchored_skip
    }

    pub fn find_span(&self, line: &[u8], from: usize) -> Option<Span> {
        match &self.inner {
            MatcherInner::Literal { needle, probe } => {
                if needle.is_empty() {
                    return Some(Span {
                        start: from.min(line.len()),
                        end: from.min(line.len()),
                        caps: vec![Some((from.min(line.len()), from.min(line.len())))],
                    });
                }
                if self.fold {
                    let at = find_folded(line, needle, from)?;
                    let end = at + needle.len();
                    return Some(Span {
                        start: at,
                        end,
                        caps: vec![Some((at, end.min(line.len())))],
                    });
                }
                let at = crate::literal::find_lit(line, from, needle, *probe);
                if at >= line.len() {
                    None
                } else {
                    Some(Span {
                        start: at,
                        end: at + needle.len(),
                        caps: vec![Some((at, at + needle.len()))],
                    })
                }
            }
            MatcherInner::Regex(engine) => engine.find_at(line, from),
            MatcherInner::Slow { regex, needle, ignore_case, word } => {
                if let Some(re) = regex {
                    re.find_at(line, from)
                } else {
                    let _ = (needle, ignore_case, word);
                    None
                }
            }
        }
    }

    pub fn find_all_spans(&self, line: &[u8]) -> Vec<Span> {
        let mut out = Vec::new();
        let mut at = 0usize;
        while at <= line.len() {
            let Some(span) = self.find_span(line, at) else {
                break;
            };
            let next = if span.end > span.start {
                span.end
            } else {
                span.start.saturating_add(1)
            };
            out.push(span);
            if next <= at {
                break;
            }
            at = next;
        }
        out
    }

    pub fn program(&self) -> Option<&Program> {
        self.program.as_ref()
    }

    pub fn is_match(&self, line: &[u8]) -> bool {
        let hit = match &self.inner {
            MatcherInner::Literal { needle, probe } => {
                needle.is_empty()
                    || crate::literal::find_lit(line, 0, needle, *probe) < line.len()
            }
            MatcherInner::Regex(engine) => engine.is_match(line),
            MatcherInner::Slow {
                needle,
                ignore_case,
                word,
                regex,
            } => {
                if *ignore_case || *word {
                    if let Some(re) = regex {
                        re.is_match(line)
                    } else {
                        literal_match(line, needle, *ignore_case, *word)
                    }
                } else {
                    regex.as_ref().map(|re| re.is_match(line)).unwrap_or(false)
                }
            }
        };
        if self.invert {
            !hit
        } else {
            hit
        }
    }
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

struct CompiledHints {
    hints: Vec<Vec<u8>>,
    hint_plan: Option<AltPlan>,
    alt_req_plan: Option<AltPlan>,
    suffix_check: Option<SuffixCheck>,
    suffix_skip: usize,
}

impl CompiledHints {
    fn empty() -> Self {
        Self {
            hints: Vec::new(),
            hint_plan: None,
            alt_req_plan: None,
            suffix_check: None,
            suffix_skip: 0,
        }
    }
}

fn build_anchored(
    pattern: &str,
    hints: &[Vec<u8>],
    ignore_case: bool,
    cli: &Cli,
) -> (Option<ByteMatcher>, usize) {
    if ignore_case
        || cli.multiline
        || cli.line_regexp
        || cli.word
        || hints.len() != 1
        || hints[0].len() < 2
        || !hints[0].iter().all(|&b| b.is_ascii())
        || pattern.contains('^')
        || pattern.contains('$')
        || pattern.contains("\\b")
        || pattern.contains("\\B")
    {
        return (None, 0);
    }
    let hlen = hints[0].len();
    let mut plain_pref = pattern.len() > hlen && pattern.as_bytes()[..hlen] == hints[0][..];
    if plain_pref {
        if let Some(&nx) = pattern.as_bytes().get(hlen) {
            if matches!(nx, b'?' | b'*' | b'+' | b'{' | b'|') {
                plain_pref = false;
            }
        }
    }
    let body = if plain_pref { &pattern[hlen..] } else { pattern };
    let aq = format!("^(?:{body})");
    match ByteMatcher::compile_anchored(&aq) {
        Ok(am) => (Some(am), if plain_pref { hlen } else { 0 }),
        Err(_) => (None, 0),
    }
}

fn compile_regex_hints(pattern: &str, fold: bool) -> CompiledHints {
    let mut hints = lead_literals(pattern);
    if hints.is_empty() {
        hints = regex_prefilters(pattern);
    }
    if hints.len() < 2 {
        let teddy = crate::teddy::extract_teddy_literals_fold(pattern, fold);
        if teddy.len() >= 2 {
            hints = teddy;
        }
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
    if fold && !hints.is_empty() {
        if let Some(expanded) = crate::teddy::expand_fold_twins(&hints) {
            hints = expanded;
            hints.sort();
            hints.dedup();
        } else if hints.iter().any(|h| crate::unicode::ascii_fold_risk(h)) {
            hints.clear();
        }
    }
    let hint_plan = if hints.len() >= 2 && hints.len() <= 256 && !any_has_nl(&hints) {
        Some(AltPlan::build_fold(hints.clone(), fold))
    } else {
        None
    };
    let alt_req_plan = if fold {
        None
    } else if !hints.is_empty() {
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

fn find_hint(
    data: &[u8],
    pos: usize,
    hints: &[Vec<u8>],
    plan: Option<&AltPlan>,
    fold: bool,
) -> Option<usize> {
    if pos >= data.len() || hints.is_empty() {
        return None;
    }
    if hints.len() == 1 {
        let needle = &hints[0];
        if needle.is_empty() {
            return None;
        }
        if fold {
            return crate::unicode::find_folded(data, needle, pos);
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
        let at = if fold {
            crate::unicode::find_folded(data, pref, pos).unwrap_or(data.len())
        } else {
            let probe = make_lit_probe(pref);
            crate::literal::find_lit(data, pos, pref, probe)
        };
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
        if bytes[i] == b'[' {
            if let Some(next) = skip_class(bytes, i) {
                i = next;
                continue;
            }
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
                if let Some(next) = skip_class(bytes, i) {
                    i = next;
                }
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
    let end = skip_class(bytes, start)?;
    let mut probe = start + 1;
    while probe + 1 < end.saturating_sub(1) {
        if bytes[probe] == b'\\' {
            probe += 2;
            continue;
        }
        if bytes[probe] == b'['
            || (matches!(bytes[probe], b'&' | b'-' | b'~') && bytes[probe + 1] == bytes[probe])
        {
            return None;
        }
        probe += 1;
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
    fn nested_class_cli_matches_consonant() {
        let cli = crate::cli::Cli {
            pattern: r"[a-z&&[^aeiou]]".to_string(),
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).expect("compile nested class");
        assert!(m.is_match(b"b"), "hints={:?}", m.hints());
        assert!(
            m.hints().iter().all(|h| h != b"a-z&&"),
            "class text must not become a required literal: {:?}",
            m.hints()
        );
        assert!(!m.is_match(b"a"));
        let parsed = crate::cli::Cli::parse(["-c", "--", "[a-z&&[^aeiou]]", "cls.txt"]).unwrap();
        assert_eq!(parsed.pattern, "[a-z&&[^aeiou]]");
        let m2 = crate::matcher::Matcher::new(&parsed).unwrap();
        assert!(m2.is_match(b"b"), "parsed pattern {:?}", parsed.pattern);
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
        assert_eq!(stats.count, 1, "count path dropped the nested-class match");
    }

    #[test]
    fn posix_bre_bounds_compile_and_match() {
        let p = crate::prog::Program::compile(
            r"a\{2\}",
            &crate::prog::CompileOpts {
                ignore_case: false,
                unicode: true,
                multiline: false,
                dotall: false,
                pcre: false,
                dialect: crate::prog::Dialect::PosixBre,
            },
        )
        .expect("compile BRE bounds");
        assert!(p.is_match(b"aaa"));
        assert!(!p.is_match(b"a"));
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
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(!m.uses_regex_crate());
        assert!(m.hint_plan_uses_teddy());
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

    #[test]
    fn unicode_fold_matches_long_s() {
        let cli = crate::cli::Cli {
            pattern: "s".into(),
            ignore_case: true,
            fixed: true,
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(m.is_match("ſ".as_bytes()));
        assert!(m.is_match(b"S"));
    }

    #[test]
    fn case_insensitive_regex_finds_long_s() {
        let cli = crate::cli::Cli {
            pattern: "(status|street|stone|stand)".into(),
            ignore_case: true,
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(m.is_match("ſtatus".as_bytes()));
        assert!(m.is_match(b"STATUS"));
        let teddy = crate::teddy::extract_teddy_literals_fold(&cli.pattern, true);
        assert!(teddy.iter().any(|n| n.windows(2).any(|w| w == "ſ".as_bytes())));
    }

    #[test]
    fn pcre_lookahead_compiles_and_matches() {
        let cli = crate::cli::Cli {
            pattern: r"foo(?=bar)".into(),
            engine: crate::cli::EngineKind::Pcre2,
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(m.is_match(b"foobar"));
        assert!(!m.is_match(b"foobaz"));
    }

    #[test]
    fn lazy_repeat_compiles() {
        let cli = crate::cli::Cli {
            pattern: r"a.*?b".into(),
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(m.is_match(b"aXXb"));
        let spans = m.find_all_spans(b"aXXbYY");
        assert_eq!(spans[0].end, 4);
    }

    #[test]
    fn previously_crate_only_verbose_and_word_boundary_match() {
        let cli = crate::cli::Cli {
            pattern: r"(?x)foo \s+ bar".into(),
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(!m.uses_regex_crate());
        assert!(m.is_match(b"foo   bar"));
        assert!(!m.is_match(b"foobar"));

        let cli = crate::cli::Cli {
            pattern: r"\bword\b".into(),
            ..crate::cli::Cli::default()
        };
        let m = crate::matcher::Matcher::new(&cli).unwrap();
        assert!(!m.uses_regex_crate());
        assert!(m.is_match(b"a word here"));
        assert!(!m.is_match(b"sword"));
    }
}
