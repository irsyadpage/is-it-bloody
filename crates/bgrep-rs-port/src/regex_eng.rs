//! ASCII/byte regex compiler and matcher for the close port.
//!
//! Blood compiles a pattern once, then scans bytes with a DFA when the
//! determinized table fits. This module follows that strategy for the
//! published ASCII class: parse, Thompson NFA, subset DFA, and an NFA
//! simulation fallback. Patterns this engine cannot compile are handed to
//! the Pike/PCRE program.

use std::sync::Arc;

const MAX_NFA: usize = 4096;
const MAX_DFA: usize = 2048;
const MAX_REPEAT: u32 = 64;

#[derive(Clone, Debug)]
enum Ast {
    Empty,
    Byte(u8),
    Class([u64; 4]),
    Any,
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat {
        inner: Box<Ast>,
        min: u32,
        max: Option<u32>,
    },
    Start,
    End,
}

#[derive(Clone, Copy)]
enum Node {
    Byte { set: [u64; 4], next: u32 },
    Split { a: u32, b: u32 },
    AssertStart { next: u32 },
    AssertEnd { next: u32 },
    Match,
    Jmp { next: u32 },
}

#[derive(Clone)]
struct Nfa {
    nodes: Vec<Node>,
    start: u32,
}

#[derive(Clone)]
struct ByteDfa {
    next: Arc<Vec<u32>>,
    accept: Arc<Vec<bool>>,
    start: u32,
}

/// Compiled byte matcher. `is_match` is true when the pattern matches
/// anywhere in the line, matching ripgrep's default line search.
#[derive(Clone)]
pub struct ByteMatcher {
    nfa: Nfa,
    dfa: Option<ByteDfa>,
    anchored: bool,
    needs_end: bool,
}

impl ByteMatcher {
    pub fn compile(pattern: &str) -> Result<Self, String> {
        Self::compile_opt(pattern, false)
    }

    pub fn compile_anchored(pattern: &str) -> Result<Self, String> {
        Self::compile_opt(pattern, true)
    }

    fn compile_opt(pattern: &str, force_anchored: bool) -> Result<Self, String> {
        if pattern.bytes().any(|b| b >= 0x80) {
            return Err("non-ascii pattern".into());
        }
        if class_needs_set_ops(pattern) {
            return Err("nested class or set operator".into());
        }
        let ast = parse(pattern)?;
        let anchored = force_anchored || ast_anchored_start(&ast);
        let needs_end = ast_needs_end(&ast);
        let nfa = compile_nfa(&ast)?;
        let dfa = if needs_end {
            None
        } else {
            build_dfa(&nfa, anchored, needs_end)
        };
        Ok(Self {
            nfa,
            dfa,
            anchored,
            needs_end,
        })
    }

    #[cfg(test)]
    pub fn has_dfa(&self) -> bool {
        self.dfa.is_some()
    }
}

fn ast_anchored_start(ast: &Ast) -> bool {
    match ast {
        Ast::Start => true,
        Ast::Concat(parts) => parts.first().map(ast_anchored_start).unwrap_or(false),
        Ast::Alt(arms) => !arms.is_empty() && arms.iter().all(ast_anchored_start),
        Ast::Repeat { inner, min, .. } if *min > 0 => ast_anchored_start(inner),
        _ => false,
    }
}

fn ast_needs_end(ast: &Ast) -> bool {
    match ast {
        Ast::End => true,
        Ast::Concat(parts) => parts.last().map(ast_needs_end).unwrap_or(false),
        Ast::Alt(arms) => !arms.is_empty() && arms.iter().all(ast_needs_end),
        Ast::Repeat { inner, min, .. } if *min > 0 => ast_needs_end(inner),
        _ => false,
    }
}

fn class_needs_set_ops(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == b'[' {
            i += 1;
            if b.get(i) == Some(&b'^') {
                i += 1;
            }
            if b.get(i) == Some(&b']') {
                i += 1;
            }
            let mut depth = 1i32;
            while i < b.len() && depth > 0 {
                if b[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if b[i] == b'[' {
                    if b.get(i + 1) != Some(&b':') {
                        return true;
                    }
                }
                if i + 1 < b.len()
                    && matches!(b[i], b'&' | b'-' | b'~')
                    && b[i + 1] == b[i]
                    && b[i] != b'-'
                {
                    return true;
                }
                if i + 1 < b.len() && b[i] == b'-' && b[i + 1] == b'-' {
                    // `--` is a set difference in the default dialect.
                    return true;
                }
                if b[i] == b']' {
                    depth -= 1;
                    i += 1;
                    continue;
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    false
}

fn parse(pattern: &str) -> Result<Ast, String> {
    let mut p = Parser {
        bytes: pattern.as_bytes(),
        i: 0,
    };
    let ast = p.parse_alt()?;
    if p.i != p.bytes.len() {
        return Err("trailing pattern bytes".into());
    }
    Ok(ast)
}

struct Parser<'a> {
    bytes: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.i += 1;
        Some(b)
    }

    fn parse_alt(&mut self) -> Result<Ast, String> {
        let mut arms = vec![self.parse_concat()?];
        while self.peek() == Some(b'|') {
            self.i += 1;
            arms.push(self.parse_concat()?);
        }
        if arms.len() == 1 {
            Ok(arms.pop().unwrap())
        } else {
            Ok(Ast::Alt(arms))
        }
    }

    fn parse_concat(&mut self) -> Result<Ast, String> {
        let mut parts = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'|' || b == b')' {
                break;
            }
            parts.push(self.parse_repeat()?);
        }
        match parts.len() {
            0 => Ok(Ast::Empty),
            1 => Ok(parts.pop().unwrap()),
            _ => Ok(Ast::Concat(parts)),
        }
    }

    fn parse_repeat(&mut self) -> Result<Ast, String> {
        let atom = self.parse_atom()?;
        let Some(b) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = match b {
            b'*' => {
                self.i += 1;
                (0, None)
            }
            b'+' => {
                self.i += 1;
                (1, None)
            }
            b'?' => {
                self.i += 1;
                (0, Some(1))
            }
            b'{' => {
                if let Some(q) = self.try_counted()? {
                    q
                } else {
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };
        if self.peek() == Some(b'?') || self.peek() == Some(b'+') {
            // Lazy/possessive repeats are compiled by the Pike/PCRE program.
            return Err("lazy or possessive quantifier".into());
        }
        if min > MAX_REPEAT || max.map(|m| m > MAX_REPEAT).unwrap_or(false) {
            return Err("repeat too large".into());
        }
        Ok(Ast::Repeat {
            inner: Box::new(atom),
            min,
            max,
        })
    }

    fn try_counted(&mut self) -> Result<Option<(u32, Option<u32>)>, String> {
        let start = self.i;
        self.i += 1;
        let min = match self.parse_u32() {
            Some(n) => n,
            None => {
                self.i = start;
                return Ok(None);
            }
        };
        let max = if self.peek() == Some(b',') {
            self.i += 1;
            if self.peek() == Some(b'}') {
                None
            } else {
                match self.parse_u32() {
                    Some(n) => Some(n),
                    None => {
                        self.i = start;
                        return Ok(None);
                    }
                }
            }
        } else {
            Some(min)
        };
        if self.peek() != Some(b'}') {
            self.i = start;
            return Ok(None);
        }
        self.i += 1;
        if let Some(m) = max {
            if m < min {
                return Err("invalid repeat range".into());
            }
        }
        Ok(Some((min, max)))
    }

    fn parse_u32(&mut self) -> Option<u32> {
        let start = self.i;
        let mut n = 0u32;
        while let Some(b) = self.peek() {
            if !b.is_ascii_digit() {
                break;
            }
            n = n.saturating_mul(10).saturating_add((b - b'0') as u32);
            self.i += 1;
        }
        if self.i == start {
            None
        } else {
            Some(n)
        }
    }

    fn parse_atom(&mut self) -> Result<Ast, String> {
        match self.bump() {
            Some(b'.') => Ok(Ast::Any),
            Some(b'^') => Ok(Ast::Start),
            Some(b'$') => Ok(Ast::End),
            Some(b'(') => self.parse_group(),
            Some(b'[') => self.parse_class(),
            Some(b'\\') => self.parse_escape(),
            Some(b')') | Some(b'|') => Err("unexpected meta".into()),
            Some(b'*') | Some(b'+') | Some(b'?') => Err("quantifier without atom".into()),
            Some(b) => Ok(Ast::Byte(b)),
            None => Err("unexpected end of pattern".into()),
        }
    }

    fn parse_group(&mut self) -> Result<Ast, String> {
        if self.peek() == Some(b'?') {
            self.i += 1;
            match self.bump() {
                Some(b':') => {}
                Some(b'P') | Some(b'<') => return Err("named capture".into()),
                Some(b'=') | Some(b'!') => return Err("lookaround".into()),
                Some(b'#') => return Err("comment group".into()),
                _ => return Err("unsupported group".into()),
            }
        }
        let inner = self.parse_alt()?;
        if self.bump() != Some(b')') {
            return Err("unclosed group".into());
        }
        Ok(inner)
    }

    fn parse_class(&mut self) -> Result<Ast, String> {
        let mut set = [0u64; 4];
        let mut negated = false;
        if self.peek() == Some(b'^') {
            negated = true;
            self.i += 1;
        }
        let mut any = false;
        if self.peek() == Some(b']') {
            set_bit(&mut set, b']');
            self.i += 1;
            any = true;
        }
        while let Some(b) = self.peek() {
            if b == b']' {
                self.i += 1;
                if !any {
                    return Err("empty class".into());
                }
                if negated {
                    for i in 0..4 {
                        set[i] = !set[i];
                    }
                    // `.` / negated classes still exclude newline in this engine
                    // only when the caller matches a line; keep newline in the
                    // class unless it was listed, matching byte-mode `[^...]`.
                }
                return Ok(Ast::Class(set));
            }
            let start = self.parse_class_byte()?;
            if self.peek() == Some(b'-') && self.bytes.get(self.i + 1) != Some(&b']') {
                self.i += 1;
                let end = self.parse_class_byte()?;
                if start > end {
                    return Err("invalid class range".into());
                }
                for c in start..=end {
                    set_bit(&mut set, c);
                }
            } else {
                set_bit(&mut set, start);
            }
            any = true;
        }
        Err("unclosed class".into())
    }

    fn parse_class_byte(&mut self) -> Result<u8, String> {
        match self.bump() {
            Some(b'\\') => self.parse_escape_byte(),
            Some(b) => Ok(b),
            None => Err("unclosed class".into()),
        }
    }

    fn parse_escape(&mut self) -> Result<Ast, String> {
        match self.peek() {
            Some(b'd') => {
                self.i += 1;
                Ok(Ast::Class(digit_set()))
            }
            Some(b'D') => {
                self.i += 1;
                Ok(Ast::Class(negate_set(digit_set())))
            }
            Some(b'w') => {
                self.i += 1;
                Ok(Ast::Class(word_set()))
            }
            Some(b'W') => {
                self.i += 1;
                Ok(Ast::Class(negate_set(word_set())))
            }
            Some(b's') => {
                self.i += 1;
                Ok(Ast::Class(space_set()))
            }
            Some(b'S') => {
                self.i += 1;
                Ok(Ast::Class(negate_set(space_set())))
            }
            Some(b'b') | Some(b'B') | Some(b'A') | Some(b'z') | Some(b'p') | Some(b'P') => {
                Err("unsupported escape".into())
            }
            _ => Ok(Ast::Byte(self.parse_escape_byte()?)),
        }
    }

    fn parse_escape_byte(&mut self) -> Result<u8, String> {
        match self.bump() {
            Some(b'n') => Ok(b'\n'),
            Some(b'r') => Ok(b'\r'),
            Some(b't') => Ok(b'\t'),
            Some(b'f') => Ok(0x0c),
            Some(b'v') => Ok(0x0b),
            Some(b'0') => Ok(0),
            Some(b'x') => self.parse_hex(),
            Some(b) if b.is_ascii() => Ok(b),
            _ => Err("bad escape".into()),
        }
    }

    fn parse_hex(&mut self) -> Result<u8, String> {
        let a = self.bump().ok_or("bad hex escape")?;
        let b = self.bump().ok_or("bad hex escape")?;
        let hi = hex_val(a).ok_or("bad hex escape")?;
        let lo = hex_val(b).ok_or("bad hex escape")?;
        Ok((hi << 4) | lo)
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn set_bit(set: &mut [u64; 4], b: u8) {
    set[(b as usize) >> 6] |= 1u64 << (b & 63);
}

fn has_bit(set: &[u64; 4], b: u8) -> bool {
    set[(b as usize) >> 6] & (1u64 << (b & 63)) != 0
}

fn digit_set() -> [u64; 4] {
    let mut s = [0u64; 4];
    for c in b'0'..=b'9' {
        set_bit(&mut s, c);
    }
    s
}

fn word_set() -> [u64; 4] {
    let mut s = [0u64; 4];
    for c in b'0'..=b'9' {
        set_bit(&mut s, c);
    }
    for c in b'A'..=b'Z' {
        set_bit(&mut s, c);
    }
    for c in b'a'..=b'z' {
        set_bit(&mut s, c);
    }
    set_bit(&mut s, b'_');
    s
}

fn space_set() -> [u64; 4] {
    let mut s = [0u64; 4];
    for c in [b' ', b'\t', b'\n', b'\r', 0x0b, 0x0c] {
        set_bit(&mut s, c);
    }
    s
}

fn negate_set(mut set: [u64; 4]) -> [u64; 4] {
    for w in &mut set {
        *w = !*w;
    }
    set
}

fn any_set() -> [u64; 4] {
    let mut s = [u64::MAX; 4];
    // `.` does not match newline.
    s[(b'\n' as usize) >> 6] &= !(1u64 << (b'\n' & 63));
    s
}

fn compile_nfa(ast: &Ast) -> Result<Nfa, String> {
    let mut nodes = Vec::new();
    let match_id = add_node(&mut nodes, Node::Match)?;
    let start = compile_ast(ast, match_id, &mut nodes)?;
    Ok(Nfa { nodes, start })
}

fn add_node(nodes: &mut Vec<Node>, node: Node) -> Result<u32, String> {
    if nodes.len() >= MAX_NFA {
        return Err("nfa too large".into());
    }
    let id = nodes.len() as u32;
    nodes.push(node);
    Ok(id)
}

fn compile_ast(ast: &Ast, next: u32, nodes: &mut Vec<Node>) -> Result<u32, String> {
    match ast {
        Ast::Empty => Ok(next),
        Ast::Byte(b) => {
            let mut set = [0u64; 4];
            set_bit(&mut set, *b);
            add_node(nodes, Node::Byte { set, next })
        }
        Ast::Class(set) => add_node(nodes, Node::Byte { set: *set, next }),
        Ast::Any => add_node(
            nodes,
            Node::Byte {
                set: any_set(),
                next,
            },
        ),
        Ast::Start => add_node(nodes, Node::AssertStart { next }),
        Ast::End => add_node(nodes, Node::AssertEnd { next }),
        Ast::Concat(parts) => {
            let mut cur = next;
            for part in parts.iter().rev() {
                cur = compile_ast(part, cur, nodes)?;
            }
            Ok(cur)
        }
        Ast::Alt(arms) => {
            if arms.is_empty() {
                return Ok(next);
            }
            let mut cur = compile_ast(arms.last().unwrap(), next, nodes)?;
            for arm in arms.iter().rev().skip(1) {
                let left = compile_ast(arm, next, nodes)?;
                cur = add_node(nodes, Node::Split { a: left, b: cur })?;
            }
            Ok(cur)
        }
        Ast::Repeat { inner, min, max } => compile_repeat(inner, *min, *max, next, nodes),
    }
}

fn compile_repeat(
    inner: &Ast,
    min: u32,
    max: Option<u32>,
    next: u32,
    nodes: &mut Vec<Node>,
) -> Result<u32, String> {
    let mut tail = match max {
        None => {
            // greedy star of `inner` then `next`
            let split_id = add_node(nodes, Node::Jmp { next: 0 })?;
            let body = compile_ast(inner, split_id, nodes)?;
            nodes[split_id as usize] = Node::Split { a: body, b: next };
            split_id
        }
        Some(max) => {
            let mut cur = next;
            for _ in 0..(max - min) {
                let body = compile_ast(inner, cur, nodes)?;
                cur = add_node(nodes, Node::Split { a: body, b: cur })?;
            }
            cur
        }
    };
    for _ in 0..min {
        tail = compile_ast(inner, tail, nodes)?;
    }
    Ok(tail)
}

fn build_dfa(nfa: &Nfa, anchored: bool, needs_end: bool) -> Option<ByteDfa> {
    use std::collections::HashMap;
    let start_set = epsilon_closure(nfa, &[nfa.start], true, false);
    let mut map: HashMap<Vec<u32>, u32> = HashMap::new();
    let mut states: Vec<Vec<u32>> = Vec::new();
    let mut accept = Vec::new();
    let mut next = Vec::new();
    map.insert(start_set.clone(), 0);
    states.push(start_set);
    accept.push(false);
    next.resize(256, 0);

    let mut i = 0usize;
    while i < states.len() {
        if states.len() > MAX_DFA {
            return None;
        }
        let set = states[i].clone();
        accept[i] = set_accepts(nfa, &set, false);
        for b in 0..=255u8 {
            let mut moved = Vec::new();
            for &sid in &set {
                if let Node::Byte { set: bits, next: to } = nfa.nodes[sid as usize] {
                    if has_bit(&bits, b) {
                        moved.push(to);
                    }
                }
            }
            let at_start = false;
            let mut closed = epsilon_closure(nfa, &moved, at_start, false);
            if !anchored {
                closed = epsilon_closure_add(nfa, closed, nfa.start, false, false);
            }
            let id = if let Some(&id) = map.get(&closed) {
                id
            } else {
                let id = states.len() as u32;
                map.insert(closed.clone(), id);
                states.push(closed);
                accept.push(false);
                next.resize(next.len() + 256, 0);
                id
            };
            next[i * 256 + b as usize] = id;
        }
        i += 1;
    }
    for (i, set) in states.iter().enumerate() {
        accept[i] = set_accepts(nfa, set, false);
    }
    let _ = (anchored, needs_end);
    Some(ByteDfa {
        next: Arc::new(next),
        accept: Arc::new(accept),
        start: 0,
    })
}

fn epsilon_closure_add(
    nfa: &Nfa,
    mut set: Vec<u32>,
    extra: u32,
    at_start: bool,
    at_end: bool,
) -> Vec<u32> {
    set.push(extra);
    epsilon_closure(nfa, &set, at_start, at_end)
}

fn epsilon_closure(nfa: &Nfa, seeds: &[u32], at_start: bool, at_end: bool) -> Vec<u32> {
    let mut seen = vec![false; nfa.nodes.len()];
    let mut stack: Vec<u32> = seeds.to_vec();
    let mut out = Vec::new();
    while let Some(id) = stack.pop() {
        if id as usize >= nfa.nodes.len() || seen[id as usize] {
            continue;
        }
        seen[id as usize] = true;
        match nfa.nodes[id as usize] {
            Node::Split { a, b } => {
                stack.push(a);
                stack.push(b);
            }
            Node::Jmp { next } => stack.push(next),
            Node::AssertStart { next } => {
                if at_start {
                    stack.push(next);
                }
            }
            Node::AssertEnd { next } => {
                if at_end {
                    stack.push(next);
                }
            }
            Node::Byte { .. } | Node::Match => out.push(id),
        }
    }
    out.sort_unstable();
    out
}

fn set_accepts(nfa: &Nfa, set: &[u32], at_end: bool) -> bool {
    for &id in set {
        match nfa.nodes[id as usize] {
            Node::Match => return true,
            Node::AssertEnd { next } if at_end => {
                let closed = epsilon_closure(nfa, &[next], false, true);
                if closed
                    .iter()
                    .any(|&s| matches!(nfa.nodes[s as usize], Node::Match))
                {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn dfa_is_match(dfa: &ByteDfa, line: &[u8]) -> bool {
    let mut state = dfa.start;
    if dfa.accept[state as usize] {
        return true;
    }
    for &b in line {
        state = dfa.next[state as usize * 256 + b as usize];
        if dfa.accept[state as usize] {
            return true;
        }
    }
    dfa.accept[state as usize]
}

fn nfa_is_match(nfa: &Nfa, line: &[u8], anchored: bool, _needs_end: bool) -> bool {
    let at_end0 = line.is_empty();
    let mut current = epsilon_closure(nfa, &[nfa.start], true, at_end0);
    if set_accepts(nfa, &current, at_end0) {
        return true;
    }
    for (i, &b) in line.iter().enumerate() {
        let mut moved = Vec::new();
        for &sid in &current {
            if let Node::Byte { set, next } = nfa.nodes[sid as usize] {
                if has_bit(&set, b) {
                    moved.push(next);
                }
            }
        }
        let at_end = i + 1 == line.len();
        current = epsilon_closure(nfa, &moved, false, at_end);
        if !anchored {
            current = epsilon_closure_add(nfa, current, nfa.start, false, at_end);
        }
        if set_accepts(nfa, &current, at_end) {
            return true;
        }
    }
    false
}

impl ByteMatcher {
    pub fn is_match_line(&self, line: &[u8]) -> bool {
        if self.needs_end || self.dfa.is_none() {
            nfa_is_match(&self.nfa, line, self.anchored, self.needs_end)
        } else {
            dfa_is_match(self.dfa.as_ref().unwrap(), line)
        }
    }

    /// Match `^(?:pattern)` against `data` starting at offset 0, stopping at
    /// the first newline when the pattern cannot match one.
    pub fn is_match_prefix(&self, data: &[u8]) -> bool {
        let end = data.iter().position(|&b| b == b'\n').unwrap_or(data.len());
        let line = &data[..end];
        if self.needs_end || self.dfa.is_none() {
            nfa_is_match(&self.nfa, line, true, self.needs_end)
        } else {
            dfa_is_match_anchored(self.dfa.as_ref().unwrap(), line)
        }
    }
}

fn dfa_is_match_anchored(dfa: &ByteDfa, line: &[u8]) -> bool {
    let mut state = dfa.start;
    if dfa.accept[state as usize] {
        return true;
    }
    for &b in line {
        state = dfa.next[state as usize * 256 + b as usize];
        if dfa.accept[state as usize] {
            return true;
        }
    }
    dfa.accept[state as usize]
}

#[cfg(test)]
mod tests {
    use super::ByteMatcher;

    #[test]
    fn benchmark_regex_matches_same_lines_as_regex_crate() {
        let pat = r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}";
        let m = ByteMatcher::compile(pat).expect("compile benchmark regex");
        assert!(m.has_dfa());
        assert!(m.is_match_line(b"svc-01 host=node-01 ms=850"));
        assert!(m.is_match_line(b"svc-15 host=node-01 ms=999"));
        assert!(m.is_match_line(b"svc-00 x ms=800"));
        assert!(!m.is_match_line(b"svc-16 host=node-01 ms=850"));
        assert!(!m.is_match_line(b"svc-01 host=node-01 ms=100"));
        assert!(!m.is_match_line(b"svc-20 host=node-01 ms=850"));
        assert!(!m.is_match_line(b"no match here"));
        assert!(m.is_match_line(b"prefix svc-09 tail ms=901 suffix"));
        assert!(m.is_match_line(b"svc-01ms=850"));
        assert!(!m.is_match_line(b""));
    }

    #[test]
    fn literals_and_classes_match_regex_crate() {
        let cases: &[(&str, &[u8], bool)] = &[
            (r"pub fn", b"pub fn main", true),
            (r"ERROR", b"ERROR", true),
            (r"a.c", b"abc", true),
            (r"[A-Z]{2}", b"XY", true),
            (r"foo|bar", b"bar", true),
            (r"^abc$", b"abc", true),
            (r"\d+", b"42", true),
            (r"pub fn", b"no", false),
            (r"[A-Z]{2}", b"abc", false),
        ];
        for (pat, line, expect) in cases {
            let m = ByteMatcher::compile(pat).unwrap();
            assert_eq!(m.is_match_line(line), *expect, "{pat} {:?}", line);
        }
    }

    #[test]
    fn anchored_prefix_matcher_requires_start() {
        let m = ByteMatcher::compile_anchored(r"^(?:svc-01.*ms=850)").unwrap();
        assert!(m.is_match_prefix(b"svc-01 host ms=850"));
        assert!(!m.is_match_prefix(b"xx svc-01 host ms=850"));
    }
}
