//! Ordered PikeVM and PCRE-style backtracking engines for patterns the ASCII
//! DFA cannot take: Unicode, lazy/possessive repeats, lookaround, captures,
//! and `-P` backreferences.

use crate::unicode::{decode_scalar, fold_eq, is_word_char, property};

const MAX_PROG: usize = 262_144;
const PCRE_STEP_BUDGET: u32 = 2_000_000;

#[derive(Clone, Debug)]
pub enum ClassAtom {
    Byte(u8),
    Range(u8, u8),
    Scalar(char),
    Prop { name: String, negated: bool },
    Digit { unicode: bool },
    Word { unicode: bool },
    Space { unicode: bool },
    Any { dotall: bool },
}

/// Nested `[...]` and left-associative `&&` / `--` / `~~` for the default engine.
#[derive(Clone, Debug)]
pub enum ClassExpr {
    Union { atoms: Vec<ClassAtom>, negated: bool },
    Not(Box<ClassExpr>),
    Or(Box<ClassExpr>, Box<ClassExpr>),
    And(Box<ClassExpr>, Box<ClassExpr>),
    Diff(Box<ClassExpr>, Box<ClassExpr>),
    SymDiff(Box<ClassExpr>, Box<ClassExpr>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dialect {
    Default,
    PosixBre,
    PosixEre,
}

impl Dialect {
    pub fn from_env() -> Self {
        match std::env::var("BGREP_REGEX_DIALECT") {
            Ok(v) if v.eq_ignore_ascii_case("bre") || v.eq_ignore_ascii_case("posix-bre") => {
                Self::PosixBre
            }
            Ok(v) if v.eq_ignore_ascii_case("ere") || v.eq_ignore_ascii_case("posix-ere") => {
                Self::PosixEre
            }
            _ => Self::Default,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Ast {
    Empty,
    Class { atoms: Vec<ClassAtom>, negated: bool },
    ClassExpr(ClassExpr),
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat {
        inner: Box<Ast>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
        possessive: bool,
    },
    Group {
        inner: Box<Ast>,
        capture: Option<u32>,
        name: Option<String>,
    },
    Start { abs: bool },
    End { abs: bool },
    WordBound { neg: bool, unicode: bool },
    Look {
        inner: Box<Ast>,
        behind: bool,
        positive: bool,
    },
    Backref(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Quant {
    Greedy,
    Lazy,
    Possessive,
}

#[derive(Clone)]
enum Op {
    Char { atoms: Vec<ClassAtom>, negated: bool, next: u32 },
    ClassExpr { expr: ClassExpr, next: u32 },
    Split { a: u32, b: u32 },
    Jmp { next: u32 },
    Save { slot: u32, next: u32 },
    AssertStart { abs: bool, next: u32 },
    AssertEnd { abs: bool, next: u32 },
    WordBound { neg: bool, unicode: bool, next: u32 },
    Look { prog: Vec<Op>, start: u32, behind: bool, positive: bool, next: u32 },
    Backref { slot: u32, next: u32 },
    Possessive { body: u32, max: Option<u32>, next: u32 },
    Match,
}

#[derive(Clone)]
pub struct Program {
    ops: Vec<Op>,
    start: u32,
    pub captures: u32,
    pub names: Vec<(String, u32)>,
    pub needs_pike: bool,
    ignore_case: bool,
    unicode: bool,
    multiline: bool,
    dotall: bool,
}

#[derive(Clone, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub caps: Vec<Option<(usize, usize)>>,
}

pub struct CompileOpts {
    pub ignore_case: bool,
    pub unicode: bool,
    pub multiline: bool,
    pub dotall: bool,
    pub pcre: bool,
    pub dialect: Dialect,
}

impl Program {
    pub fn compile(pattern: &str, opts: &CompileOpts) -> Result<Self, String> {
        let mut p = Parser {
            bytes: pattern.as_bytes(),
            i: 0,
            cap: 1,
            names: Vec::new(),
            unicode: opts.unicode,
            pcre: opts.pcre,
            ignore_case: opts.ignore_case,
            multiline: opts.multiline,
            dotall: opts.dotall,
            verbose: false,
        };
        let (ast, captures, names) = match opts.dialect {
            Dialect::Default => {
                let ast = p.parse_alt()?;
                if p.i != p.bytes.len() {
                    return Err("trailing pattern bytes".into());
                }
                (ast, p.cap, p.names)
            }
            Dialect::PosixBre => {
                let (ast, cap) = crate::posix::parse(pattern, true, opts)?;
                (ast, cap, Vec::new())
            }
            Dialect::PosixEre => {
                let (ast, cap) = crate::posix::parse(pattern, false, opts)?;
                (ast, cap, Vec::new())
            }
        };
        let needs_pike = ast_needs_pike(&ast) || opts.dialect != Dialect::Default;
        let mut ops = Vec::new();
        let match_id = add_op(&mut ops, Op::Match)?;
        let start = compile_ast(&ast, match_id, &mut ops)?;
        Ok(Self {
            ops,
            start,
            captures,
            names,
            needs_pike,
            ignore_case: opts.ignore_case,
            unicode: opts.unicode,
            multiline: opts.multiline,
            dotall: opts.dotall,
        })
    }

    pub fn is_match(&self, hay: &[u8]) -> bool {
        self.find_at(hay, 0).is_some()
    }

    pub fn find_at(&self, hay: &[u8], from: usize) -> Option<Span> {
        if self.has_look_or_backref() {
            pcre_find(self, hay, from)
        } else {
            pike_find(self, hay, from).or_else(|| pcre_find(self, hay, from))
        }
    }

    pub fn find_all(&self, hay: &[u8]) -> Vec<Span> {
        let mut out = Vec::new();
        let mut at = 0usize;
        while at <= hay.len() {
            let Some(span) = self.find_at(hay, at) else {
                break;
            };
            let next = if span.end > span.start {
                span.end
            } else {
                span.start + 1
            };
            out.push(span);
            if next <= at {
                break;
            }
            at = next;
        }
        out
    }

    fn has_look_or_backref(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, Op::Look { .. } | Op::Backref { .. } | Op::Possessive { .. }))
    }
}

pub fn needs_pcre(pattern: &str) -> bool {
    let b = pattern.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let n = b[i + 1];
            if n.is_ascii_digit() && n != b'0' {
                return true;
            }
            if n == b'k' || n == b'g' {
                return true;
            }
            i += 2;
            continue;
        }
        if b[i] == b'(' && i + 2 < b.len() && b[i + 1] == b'?' {
            if b[i + 2] == b'=' || b[i + 2] == b'!' {
                return true;
            }
            if b[i + 2] == b'<' && i + 3 < b.len() && (b[i + 3] == b'=' || b[i + 3] == b'!') {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn ast_needs_pike(ast: &Ast) -> bool {
    match ast {
        Ast::Look { .. } | Ast::Backref(_) | Ast::WordBound { .. } => true,
        Ast::Class { atoms, .. } => atoms.iter().any(|a| {
            matches!(
                a,
                ClassAtom::Scalar(_) | ClassAtom::Prop { .. } | ClassAtom::Any { .. }
            )
        }),
        Ast::ClassExpr(expr) => class_expr_needs_pike(expr),
        Ast::Concat(v) | Ast::Alt(v) => v.iter().any(ast_needs_pike),
        Ast::Repeat { inner, greedy, possessive, .. } => {
            !*greedy || *possessive || ast_needs_pike(inner)
        }
        Ast::Group { inner, capture, .. } => capture.is_some() || ast_needs_pike(inner),
        _ => false,
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    i: usize,
    cap: u32,
    names: Vec<(String, u32)>,
    unicode: bool,
    pcre: bool,
    ignore_case: bool,
    multiline: bool,
    dotall: bool,
    verbose: bool,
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

    fn skip_verbose(&mut self) {
        if !self.verbose {
            return;
        }
        loop {
            match self.peek() {
                Some(b) if b.is_ascii_whitespace() => {
                    self.i += 1;
                }
                Some(b'#') => {
                    while let Some(c) = self.bump() {
                        if c == b'\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    fn parse_concat(&mut self) -> Result<Ast, String> {
        let mut parts = Vec::new();
        loop {
            self.skip_verbose();
            let Some(b) = self.peek() else {
                break;
            };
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
        let mut greedy = true;
        let mut possessive = false;
        if self.peek() == Some(b'?') {
            self.i += 1;
            greedy = false;
        } else if self.peek() == Some(b'+') {
            self.i += 1;
            possessive = true;
            greedy = true;
        }
        Ok(Ast::Repeat {
            inner: Box::new(atom),
            min,
            max,
            greedy,
            possessive,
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
            Some(b'.') => Ok(Ast::Class {
                atoms: vec![ClassAtom::Any { dotall: self.dotall }],
                negated: false,
            }),
            Some(b'^') => Ok(Ast::Start {
                abs: !self.multiline,
            }),
            Some(b'$') => Ok(Ast::End {
                abs: !self.multiline,
            }),
            Some(b'(') => self.parse_group(),
            Some(b'[') => self.parse_class(),
            Some(b'\\') => self.parse_escape(),
            Some(b')') | Some(b'|') => Err("unexpected meta".into()),
            Some(b'*') | Some(b'+') | Some(b'?') => Err("quantifier without atom".into()),
            Some(b) if b < 0x80 => Ok(self.literal_byte(b)),
            Some(_) => {
                self.i -= 1;
                let (c, w) = decode_scalar(self.bytes, self.i).ok_or("bad utf-8 in pattern")?;
                self.i += w;
                Ok(self.literal_scalar(c))
            }
            None => Err("unexpected end of pattern".into()),
        }
    }

    fn literal_byte(&self, b: u8) -> Ast {
        if self.ignore_case && b.is_ascii_alphabetic() {
            let lo = b.to_ascii_lowercase();
            let hi = b.to_ascii_uppercase();
            let mut atoms = vec![ClassAtom::Byte(lo), ClassAtom::Byte(hi)];
            if self.unicode && (lo == b's' || lo == b'k') {
                atoms.push(ClassAtom::Prop {
                    name: format!("fold:{}", lo as char),
                    negated: false,
                });
            }
            Ast::Class {
                atoms,
                negated: false,
            }
        } else {
            Ast::Class {
                atoms: vec![ClassAtom::Byte(b)],
                negated: false,
            }
        }
    }

    fn literal_scalar(&self, c: char) -> Ast {
        if self.ignore_case {
            Ast::Class {
                atoms: vec![ClassAtom::Scalar(c), ClassAtom::Prop {
                    name: format!("fold:{c}"),
                    negated: false,
                }],
                negated: false,
            }
        } else {
            Ast::Class {
                atoms: vec![ClassAtom::Scalar(c)],
                negated: false,
            }
        }
    }

    fn parse_group(&mut self) -> Result<Ast, String> {
        let mut capture = None;
        let mut name = None;
        if self.peek() == Some(b'?') {
            self.i += 1;
            match self.bump() {
                Some(b':') => {}
                Some(b'i') | Some(b'm') | Some(b's') | Some(b'u') | Some(b'x') | Some(b'-') => {
                    self.i -= 1;
                    let saved = (self.ignore_case, self.multiline, self.dotall, self.unicode, self.verbose);
                    let mut negate = false;
                    while let Some(b) = self.peek() {
                        match b {
                            b':' | b')' => break,
                            b'-' => {
                                negate = true;
                                self.i += 1;
                            }
                            b'i' => {
                                self.ignore_case = !negate;
                                self.i += 1;
                            }
                            b'm' => {
                                self.multiline = !negate;
                                self.i += 1;
                            }
                            b's' => {
                                self.dotall = !negate;
                                self.i += 1;
                            }
                            b'u' => {
                                self.unicode = !negate;
                                self.i += 1;
                            }
                            b'x' => {
                                self.verbose = !negate;
                                self.i += 1;
                            }
                            _ => return Err("unsupported group".into()),
                        }
                    }
                    if self.peek() == Some(b':') {
                        self.i += 1;
                        let inner = self.parse_alt()?;
                        if self.bump() != Some(b')') {
                            return Err("unclosed group".into());
                        }
                        self.ignore_case = saved.0;
                        self.multiline = saved.1;
                        self.dotall = saved.2;
                        self.unicode = saved.3;
                        self.verbose = saved.4;
                        return Ok(inner);
                    } else if self.peek() == Some(b')') {
                        self.i += 1;
                        return Ok(Ast::Empty);
                    }
                }
                Some(b'P') => {
                    if self.bump() != Some(b'<') {
                        return Err("bad named capture".into());
                    }
                    name = Some(self.parse_name(b'>')?);
                    let id = self.cap;
                    self.cap += 1;
                    capture = Some(id);
                    self.names.push((name.clone().unwrap(), id));
                }
                Some(b'<') => {
                    if self.peek() == Some(b'=') || self.peek() == Some(b'!') {
                        let positive = self.bump() == Some(b'=');
                        let inner = self.parse_alt()?;
                        if self.bump() != Some(b')') {
                            return Err("unclosed lookbehind".into());
                        }
                        return Ok(Ast::Look {
                            inner: Box::new(inner),
                            behind: true,
                            positive,
                        });
                    }
                    name = Some(self.parse_name(b'>')?);
                    let id = self.cap;
                    self.cap += 1;
                    capture = Some(id);
                    self.names.push((name.clone().unwrap(), id));
                }
                Some(b'=') | Some(b'!') => {
                    let positive = self.bytes[self.i - 1] == b'=';
                    let inner = self.parse_alt()?;
                    if self.bump() != Some(b')') {
                        return Err("unclosed lookahead".into());
                    }
                    return Ok(Ast::Look {
                        inner: Box::new(inner),
                        behind: false,
                        positive,
                    });
                }
                Some(b'#') => {
                    while let Some(b) = self.bump() {
                        if b == b')' {
                            break;
                        }
                    }
                    return Ok(Ast::Empty);
                }
                _ => return Err("unsupported group".into()),
            }
        } else {
            let id = self.cap;
            self.cap += 1;
            capture = Some(id);
        }
        let inner = self.parse_alt()?;
        if self.bump() != Some(b')') {
            return Err("unclosed group".into());
        }
        Ok(Ast::Group {
            inner: Box::new(inner),
            capture,
            name,
        })
    }

    fn parse_name(&mut self, end: u8) -> Result<String, String> {
        let start = self.i;
        while let Some(b) = self.peek() {
            if b == end {
                let name = std::str::from_utf8(&self.bytes[start..self.i])
                    .map_err(|_| "bad capture name")?
                    .to_string();
                self.i += 1;
                return Ok(name);
            }
            self.i += 1;
        }
        Err("unclosed capture name".into())
    }

    fn parse_class(&mut self) -> Result<Ast, String> {
        let expr = self.parse_class_depth(0)?;
        Ok(match expr {
            ClassExpr::Union { atoms, negated } => Ast::Class { atoms, negated },
            ClassExpr::Not(inner) => match *inner {
                ClassExpr::Union { atoms, negated: false } => Ast::Class {
                    atoms,
                    negated: true,
                },
                other => Ast::ClassExpr(ClassExpr::Not(Box::new(other))),
            },
            other => Ast::ClassExpr(other),
        })
    }

    fn parse_class_depth(&mut self, depth: u32) -> Result<ClassExpr, String> {
        if depth >= 32 {
            return Err("character classes nest too deep".into());
        }
        let mut negated = false;
        if self.peek() == Some(b'^') {
            negated = true;
            self.i += 1;
        }
        let mut acc: Option<ClassExpr> = None;
        let mut op = ClassSetOp::None;
        let mut cur_atoms: Vec<ClassAtom> = Vec::new();
        let mut cur_extra: Vec<ClassExpr> = Vec::new();
        let mut first_item = true;
        // Default dialect reads a leading `-` run as literals (`[--a]`); PCRE2
        // makes `[--a]` the range `-`..`a`.
        while !self.pcre && self.peek() == Some(b'-') {
            self.i += 1;
            cur_atoms.push(ClassAtom::Byte(b'-'));
            first_item = false;
        }
        if self.peek() == Some(b']') && first_item {
            cur_atoms.push(ClassAtom::Byte(b']'));
            self.i += 1;
            first_item = false;
        }
        loop {
            let Some(b) = self.peek() else {
                return Err("unclosed class".into());
            };
            if b == b']' && !first_item {
                self.i += 1;
                break;
            }
            if !self.pcre
                && matches!(b, b'&' | b'-' | b'~')
                && self.bytes.get(self.i + 1) == Some(&b)
            {
                let cur_expr = operand_expr(std::mem::take(&mut cur_atoms), std::mem::take(&mut cur_extra));
                acc = Some(apply_set_op(op, acc, cur_expr));
                op = match b {
                    b'&' => ClassSetOp::And,
                    b'-' => ClassSetOp::Diff,
                    _ => ClassSetOp::SymDiff,
                };
                self.i += 2;
                first_item = false;
                continue;
            }
            let item = self.parse_class_item(depth)?;
            first_item = false;
            if let ClassItem::Atom(start_atom) = &item {
                if self.peek() == Some(b'-') && self.i + 1 < self.bytes.len() {
                    let after = self.bytes[self.i + 1];
                    if after != b']' && (self.pcre || after != b'-') {
                        self.i += 1;
                        if self.peek() == Some(b']') {
                            push_operand(&mut cur_atoms, &mut cur_extra, item);
                            cur_atoms.push(ClassAtom::Byte(b'-'));
                            continue;
                        }
                        let end_item = self.parse_class_item(depth)?;
                        match (start_atom, end_item) {
                            (ClassAtom::Byte(a), ClassItem::Atom(ClassAtom::Byte(b))) => {
                                let (lo, hi) = ordered_range(*a, b, self.pcre)?;
                                cur_atoms.push(ClassAtom::Range(lo, hi));
                            }
                            (ClassAtom::Scalar(a), ClassItem::Atom(ClassAtom::Scalar(b))) => {
                                let (lo, hi) = if *a <= b {
                                    (*a, b)
                                } else if self.pcre {
                                    (b, *a)
                                } else {
                                    return Err("invalid class range".into());
                                };
                                for c in (lo as u32)..=(hi as u32) {
                                    if let Some(ch) = char::from_u32(c) {
                                        cur_atoms.push(ClassAtom::Scalar(ch));
                                    }
                                }
                            }
                            (ClassAtom::Byte(a), ClassItem::Atom(ClassAtom::Scalar(b)))
                                if (*a as u32) <= (b as u32) || self.pcre =>
                            {
                                if !self.pcre && (*a as u32) > (b as u32) {
                                    return Err("invalid class range".into());
                                }
                                let lo = (*a as u32).min(b as u32);
                                let hi = (*a as u32).max(b as u32);
                                for c in lo..=hi {
                                    if let Some(ch) = char::from_u32(c) {
                                        if ch.is_ascii() {
                                            cur_atoms.push(ClassAtom::Byte(ch as u8));
                                        } else {
                                            cur_atoms.push(ClassAtom::Scalar(ch));
                                        }
                                    }
                                }
                            }
                            _ => return Err("invalid class range".into()),
                        }
                        continue;
                    }
                }
            }
            push_operand(&mut cur_atoms, &mut cur_extra, item);
        }
        if cur_atoms.is_empty() && cur_extra.is_empty() && acc.is_none() {
            return Err("empty class".into());
        }
        let cur_expr = operand_expr(cur_atoms, cur_extra);
        let mut result = apply_set_op(op, acc, cur_expr);
        if negated {
            result = ClassExpr::Not(Box::new(result));
        }
        Ok(result)
    }

    fn parse_class_item(&mut self, depth: u32) -> Result<ClassItem, String> {
        if self.peek() == Some(b'[') {
            if self.bytes.get(self.i + 1) == Some(&b':') {
                return Ok(ClassItem::Atom(self.parse_posix_in_class()?));
            }
            if self.pcre {
                self.i += 1;
                return Ok(ClassItem::Atom(ClassAtom::Byte(b'[')));
            }
            self.i += 1;
            let nested = self.parse_class_depth(depth + 1)?;
            return Ok(ClassItem::Expr(nested));
        }
        Ok(ClassItem::Atom(self.parse_class_atom()?))
    }

    fn parse_posix_in_class(&mut self) -> Result<ClassAtom, String> {
        self.i += 2;
        let mut posix_neg = false;
        if self.peek() == Some(b'^') {
            posix_neg = true;
            self.i += 1;
        }
        let start = self.i;
        while self.i + 1 < self.bytes.len()
            && !(self.bytes[self.i] == b':' && self.bytes[self.i + 1] == b']')
        {
            self.i += 1;
        }
        let name = std::str::from_utf8(&self.bytes[start..self.i]).unwrap_or("");
        self.i = (self.i + 2).min(self.bytes.len());
        if posix_neg {
            Ok(ClassAtom::Prop {
                name: format!("notposix:{name}"),
                negated: false,
            })
        } else {
            Ok(posix_atom(name, self.unicode && self.pcre))
        }
    }

    fn parse_class_atom(&mut self) -> Result<ClassAtom, String> {
        match self.bump() {
            Some(b'\\') => self.parse_escape_atom(),
            Some(b) if b < 0x80 => Ok(ClassAtom::Byte(b)),
            Some(_) => {
                self.i -= 1;
                let (c, w) = decode_scalar(self.bytes, self.i).ok_or("bad utf-8 class")?;
                self.i += w;
                Ok(ClassAtom::Scalar(c))
            }
            None => Err("unclosed class".into()),
        }
    }

    fn parse_escape(&mut self) -> Result<Ast, String> {
        match self.peek() {
            Some(b'b') => {
                self.i += 1;
                Ok(Ast::WordBound {
                    neg: false,
                    unicode: self.unicode,
                })
            }
            Some(b'B') => {
                self.i += 1;
                Ok(Ast::WordBound {
                    neg: true,
                    unicode: self.unicode,
                })
            }
            Some(b'A') => {
                self.i += 1;
                Ok(Ast::Start { abs: true })
            }
            Some(b'z') | Some(b'Z') => {
                self.i += 1;
                Ok(Ast::End { abs: true })
            }
            Some(b) if b.is_ascii_digit() && b != b'0' && self.pcre => {
                let mut n = (b - b'0') as u32;
                self.i += 1;
                while let Some(d) = self.peek() {
                    if !d.is_ascii_digit() {
                        break;
                    }
                    n = n.saturating_mul(10).saturating_add((d - b'0') as u32);
                    self.i += 1;
                }
                Ok(Ast::Backref(n))
            }
            Some(b'k') | Some(b'g') if self.pcre => {
                self.i += 1;
                let end = match self.bump() {
                    Some(b'<') => b'>',
                    Some(b'\'') => b'\'',
                    Some(b'{') => b'}',
                    _ => return Err("bad named backref".into()),
                };
                let name = self.parse_name(end)?;
                let slot = self
                    .names
                    .iter()
                    .find(|(n, _)| n == &name)
                    .map(|(_, id)| *id)
                    .ok_or_else(|| format!("unknown capture {name}"))?;
                Ok(Ast::Backref(slot))
            }
            _ => {
                let atom = self.parse_escape_atom()?;
                Ok(Ast::Class {
                    atoms: vec![atom],
                    negated: false,
                })
            }
        }
    }

    fn parse_escape_atom(&mut self) -> Result<ClassAtom, String> {
        match self.bump() {
            Some(b'd') => Ok(ClassAtom::Digit {
                unicode: self.unicode,
            }),
            Some(b'D') => Ok(ClassAtom::Prop {
                name: "notdigit".into(),
                negated: false,
            }),
            Some(b'w') => Ok(ClassAtom::Word {
                unicode: self.unicode,
            }),
            Some(b'W') => Ok(ClassAtom::Prop {
                name: "notword".into(),
                negated: false,
            }),
            Some(b's') => Ok(ClassAtom::Space {
                unicode: self.unicode,
            }),
            Some(b'S') => Ok(ClassAtom::Prop {
                name: "notspace".into(),
                negated: false,
            }),
            Some(b'b') => Ok(ClassAtom::Prop {
                name: "wordboundary-as-class".into(),
                negated: false,
            }),
            Some(b'p') | Some(b'P') => {
                let negated = self.bytes[self.i - 1] == b'P';
                let name = if self.peek() == Some(b'{') {
                    self.i += 1;
                    let start = self.i;
                    while self.peek().is_some() && self.peek() != Some(b'}') {
                        self.i += 1;
                    }
                    let n = std::str::from_utf8(&self.bytes[start..self.i])
                        .unwrap_or("")
                        .to_string();
                    if self.peek() == Some(b'}') {
                        self.i += 1;
                    }
                    n
                } else {
                    let c = self.bump().ok_or("bad unicode property")?;
                    (c as char).to_string()
                };
                Ok(ClassAtom::Prop { name, negated })
            }
            Some(b'n') => Ok(ClassAtom::Byte(b'\n')),
            Some(b'r') => Ok(ClassAtom::Byte(b'\r')),
            Some(b't') => Ok(ClassAtom::Byte(b'\t')),
            Some(b'a') => Ok(ClassAtom::Byte(0x07)),
            Some(b'f') => Ok(ClassAtom::Byte(0x0c)),
            Some(b'v') => Ok(ClassAtom::Byte(0x0b)),
            Some(b'0') => Ok(ClassAtom::Byte(0)),
            Some(b'u') | Some(b'U') => {
                let kind = self.bytes[self.i - 1];
                self.parse_unicode_escape(kind)
            }
            Some(b'x') => {
                if self.peek() == Some(b'{') {
                    self.i += 1;
                    let mut n = 0u32;
                    while let Some(b) = self.peek() {
                        if b == b'}' {
                            self.i += 1;
                            break;
                        }
                        n = n * 16 + hex_val(b).ok_or("bad hex")? as u32;
                        self.i += 1;
                    }
                    let c = char::from_u32(n).ok_or("bad unicode escape")?;
                    Ok(ClassAtom::Scalar(c))
                } else {
                    let a = self.bump().ok_or("bad hex")?;
                    let b = self.bump().ok_or("bad hex")?;
                    Ok(ClassAtom::Byte((hex_val(a).ok_or("bad hex")? << 4) | hex_val(b).ok_or("bad hex")?))
                }
            }
            Some(b) if !b.is_ascii_alphanumeric() => Ok(ClassAtom::Byte(b)),
            Some(_) => Err("unknown escape".into()),
            None => Err("bad escape".into()),
        }
    }

    fn parse_unicode_escape(&mut self, kind: u8) -> Result<ClassAtom, String> {
        if self.peek() == Some(b'{') {
            self.i += 1;
            let mut n = 0u32;
            let mut digits = 0;
            while let Some(b) = self.peek() {
                if b == b'}' {
                    self.i += 1;
                    break;
                }
                n = n * 16 + hex_val(b).ok_or("bad unicode escape")? as u32;
                digits += 1;
                self.i += 1;
            }
            if digits == 0 {
                return Err("bad unicode escape".into());
            }
            let c = char::from_u32(n).ok_or("bad unicode escape")?;
            return Ok(ClassAtom::Scalar(c));
        }
        let width = if kind == b'u' { 4 } else { 8 };
        let mut n = 0u32;
        for _ in 0..width {
            let b = self.bump().ok_or("bad unicode escape")?;
            n = n * 16 + hex_val(b).ok_or("bad unicode escape")? as u32;
        }
        let c = char::from_u32(n).ok_or("bad unicode escape")?;
        Ok(ClassAtom::Scalar(c))
    }
}

#[derive(Clone, Copy)]
enum ClassSetOp {
    None,
    And,
    Diff,
    SymDiff,
}

enum ClassItem {
    Atom(ClassAtom),
    Expr(ClassExpr),
}

fn union_expr(atoms: Vec<ClassAtom>) -> ClassExpr {
    ClassExpr::Union {
        atoms,
        negated: false,
    }
}

fn operand_expr(atoms: Vec<ClassAtom>, extra: Vec<ClassExpr>) -> ClassExpr {
    if extra.is_empty() {
        return union_expr(atoms);
    }
    let mut parts = extra;
    if !atoms.is_empty() {
        parts.insert(0, union_expr(atoms));
    }
    if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        // Nested classes union with sibling atoms: fold left as successive unions
        // represented by wrapping into a dummy And-free chain via SymDiff identity.
        // Use nested Union nodes stored as Or via Diff complement? Keep a Union
        // of flattened atoms when every extra is a Union; otherwise evaluate at
        // match time with a left-associated chain of "either".
        let mut acc = parts.remove(0);
        for p in parts {
            acc = ClassExpr::Or(Box::new(acc), Box::new(p));
        }
        acc
    }
}

fn push_operand(atoms: &mut Vec<ClassAtom>, extra: &mut Vec<ClassExpr>, item: ClassItem) {
    match item {
        ClassItem::Atom(a) => atoms.push(a),
        ClassItem::Expr(ClassExpr::Union { atoms: nested, negated: false }) => {
            atoms.extend(nested);
        }
        ClassItem::Expr(e) => extra.push(e),
    }
}

fn apply_set_op(op: ClassSetOp, acc: Option<ClassExpr>, cur: ClassExpr) -> ClassExpr {
    let Some(left) = acc else {
        return cur;
    };
    match op {
        ClassSetOp::None => cur,
        ClassSetOp::And => ClassExpr::And(Box::new(left), Box::new(cur)),
        ClassSetOp::Diff => ClassExpr::Diff(Box::new(left), Box::new(cur)),
        ClassSetOp::SymDiff => ClassExpr::SymDiff(Box::new(left), Box::new(cur)),
    }
}

fn ordered_range(a: u8, b: u8, pcre: bool) -> Result<(u8, u8), String> {
    if a <= b {
        Ok((a, b))
    } else if pcre {
        Ok((b, a))
    } else {
        Err("invalid class range".into())
    }
}

fn class_expr_needs_pike(expr: &ClassExpr) -> bool {
    match expr {
        ClassExpr::Union { atoms, .. } => atoms.iter().any(|a| {
            matches!(
                a,
                ClassAtom::Scalar(_) | ClassAtom::Prop { .. } | ClassAtom::Any { .. }
            )
        }),
        ClassExpr::Not(inner) => class_expr_needs_pike(inner),
        ClassExpr::Or(a, b)
        | ClassExpr::And(a, b)
        | ClassExpr::Diff(a, b)
        | ClassExpr::SymDiff(a, b) => class_expr_needs_pike(a) || class_expr_needs_pike(b),
    }
}

fn posix_atom(name: &str, unicode: bool) -> ClassAtom {
    match name {
        "digit" => ClassAtom::Digit { unicode },
        "word" => ClassAtom::Word { unicode },
        "space" => ClassAtom::Space { unicode },
        "alpha" if unicode => ClassAtom::Prop {
            name: "L".into(),
            negated: false,
        },
        "alnum" if unicode => ClassAtom::Prop {
            name: "Alnum".into(),
            negated: false,
        },
        "upper" if unicode => ClassAtom::Prop {
            name: "Lu".into(),
            negated: false,
        },
        "lower" if unicode => ClassAtom::Prop {
            name: "Ll".into(),
            negated: false,
        },
        "alpha" | "alnum" | "ascii" | "blank" | "cntrl" | "graph" | "print" | "punct"
        | "upper" | "lower" | "xdigit" => ClassAtom::Prop {
            name: format!("posix:{name}"),
            negated: false,
        },
        other => ClassAtom::Prop {
            name: other.to_string(),
            negated: false,
        },
    }
}

fn posix_byte(name: &str, b: u8) -> bool {
    let is_d = b.is_ascii_digit();
    let is_u = b.is_ascii_uppercase();
    let is_l = b.is_ascii_lowercase();
    let is_a = is_u || is_l;
    let is_g = (0x21..=0x7e).contains(&b);
    match name {
        "alnum" => is_a || is_d,
        "alpha" => is_a,
        "ascii" => b < 128,
        "blank" => b == 9 || b == 32,
        "cntrl" => b < 32 || b == 127,
        "digit" => is_d,
        "graph" => is_g,
        "lower" => is_l,
        "print" => (0x20..=0x7e).contains(&b),
        "punct" => is_g && !is_a && !is_d,
        "space" => matches!(b, 9..=13 | 32),
        "upper" => is_u,
        "word" => is_a || is_d || b == b'_',
        "xdigit" => is_d || (b'A'..=b'F').contains(&b) || (b'a'..=b'f').contains(&b),
        _ => false,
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

fn add_op(ops: &mut Vec<Op>, op: Op) -> Result<u32, String> {
    if ops.len() >= MAX_PROG {
        return Err("program too large".into());
    }
    let id = ops.len() as u32;
    ops.push(op);
    Ok(id)
}

fn compile_ast(ast: &Ast, next: u32, ops: &mut Vec<Op>) -> Result<u32, String> {
    match ast {
        Ast::Empty => Ok(next),
        Ast::Class { atoms, negated } => add_op(
            ops,
            Op::Char {
                atoms: atoms.clone(),
                negated: *negated,
                next,
            },
        ),
        Ast::ClassExpr(expr) => add_op(
            ops,
            Op::ClassExpr {
                expr: expr.clone(),
                next,
            },
        ),
        Ast::Start { abs } => add_op(ops, Op::AssertStart { abs: *abs, next }),
        Ast::End { abs } => add_op(ops, Op::AssertEnd { abs: *abs, next }),
        Ast::WordBound { neg, unicode } => add_op(
            ops,
            Op::WordBound {
                neg: *neg,
                unicode: *unicode,
                next,
            },
        ),
        Ast::Backref(slot) => add_op(ops, Op::Backref { slot: *slot, next }),
        Ast::Concat(parts) => {
            let mut cur = next;
            for part in parts.iter().rev() {
                cur = compile_ast(part, cur, ops)?;
            }
            Ok(cur)
        }
        Ast::Alt(arms) => {
            if arms.is_empty() {
                return Ok(next);
            }
            let mut cur = compile_ast(arms.last().unwrap(), next, ops)?;
            for arm in arms.iter().rev().skip(1) {
                let left = compile_ast(arm, next, ops)?;
                cur = add_op(ops, Op::Split { a: left, b: cur })?;
            }
            Ok(cur)
        }
        Ast::Group { inner, capture, .. } => {
            let mut cur = next;
            if let Some(slot) = capture {
                cur = add_op(
                    ops,
                    Op::Save {
                        slot: slot * 2 + 1,
                        next: cur,
                    },
                )?;
            }
            cur = compile_ast(inner, cur, ops)?;
            if let Some(slot) = capture {
                cur = add_op(
                    ops,
                    Op::Save {
                        slot: slot * 2,
                        next: cur,
                    },
                )?;
            }
            Ok(cur)
        }
        Ast::Repeat {
            inner,
            min,
            max,
            greedy,
            possessive,
        } => {
            if *possessive {
                compile_possessive(inner, *min, *max, next, ops)
            } else {
                compile_repeat(inner, *min, *max, *greedy, false, next, ops)
            }
        }
        Ast::Look {
            inner,
            behind,
            positive,
        } => {
            let mut sub = Vec::new();
            let m = add_op(&mut sub, Op::Match)?;
            let start = compile_ast(inner, m, &mut sub)?;
            add_op(
                ops,
                Op::Look {
                    prog: sub,
                    start,
                    behind: *behind,
                    positive: *positive,
                    next,
                },
            )
        }
    }
}

fn compile_possessive(
    inner: &Ast,
    min: u32,
    max: Option<u32>,
    next: u32,
    ops: &mut Vec<Op>,
) -> Result<u32, String> {
    let mut tail = next;
    match max {
        None => {
            let done = add_op(ops, Op::Match)?;
            let body = compile_ast(inner, done, ops)?;
            tail = add_op(
                ops,
                Op::Possessive {
                    body,
                    max: None,
                    next: tail,
                },
            )?;
        }
        Some(max) => {
            let extra = max.saturating_sub(min);
            if extra > 0 {
                let done = add_op(ops, Op::Match)?;
                let body = compile_ast(inner, done, ops)?;
                tail = add_op(
                    ops,
                    Op::Possessive {
                        body,
                        max: Some(extra),
                        next: tail,
                    },
                )?;
            }
        }
    }
    for _ in 0..min {
        tail = compile_ast(inner, tail, ops)?;
    }
    Ok(tail)
}

fn compile_repeat(
    inner: &Ast,
    min: u32,
    max: Option<u32>,
    greedy: bool,
    possessive: bool,
    next: u32,
    ops: &mut Vec<Op>,
) -> Result<u32, String> {
    let mut tail = match max {
        None => {
            let split_id = add_op(ops, Op::Jmp { next: 0 })?;
            let body = compile_ast(inner, split_id, ops)?;
            let (a, b) = if greedy || possessive {
                (body, next)
            } else {
                (next, body)
            };
            ops[split_id as usize] = Op::Split { a, b };
            split_id
        }
        Some(max) => {
            let mut cur = next;
            for _ in 0..(max.saturating_sub(min)) {
                let body = compile_ast(inner, cur, ops)?;
                let (a, b) = if greedy || possessive {
                    (body, cur)
                } else {
                    (cur, body)
                };
                cur = add_op(ops, Op::Split { a, b })?;
            }
            cur
        }
    };
    for _ in 0..min {
        tail = compile_ast(inner, tail, ops)?;
    }
    Ok(tail)
}

fn class_matches(atoms: &[ClassAtom], negated: bool, hay: &[u8], at: usize, prog: &Program) -> Option<usize> {
    if at >= hay.len() {
        return None;
    }
    let (ch, width) = if let Some((c, w)) = decode_scalar(hay, at) {
        (c, w)
    } else {
        (hay[at] as char, 1)
    };
    let mut hit = false;
    for atom in atoms {
        if atom_matches(atom, hay, at, ch, prog) {
            hit = true;
            break;
        }
    }
    if negated {
        hit = !hit;
    }
    if !hit {
        return None;
    }
    let uses_scalar = atoms.iter().any(|a| {
        matches!(
            a,
            ClassAtom::Scalar(_) | ClassAtom::Prop { .. } | ClassAtom::Any { .. } | ClassAtom::Digit { unicode: true } | ClassAtom::Word { unicode: true } | ClassAtom::Space { unicode: true }
        )
    });
    Some(if uses_scalar { width } else { 1.min(width) })
}

fn class_expr_matches(expr: &ClassExpr, hay: &[u8], at: usize, prog: &Program) -> Option<usize> {
    if at >= hay.len() {
        return None;
    }
    let (ch, width) = if let Some((c, w)) = decode_scalar(hay, at) {
        (c, w)
    } else {
        (hay[at] as char, 1)
    };
    if !class_expr_hit(expr, hay, at, ch, prog) {
        return None;
    }
    let uses_scalar = class_expr_needs_pike(expr);
    Some(if uses_scalar { width } else { 1.min(width) })
}

fn class_expr_hit(expr: &ClassExpr, hay: &[u8], at: usize, ch: char, prog: &Program) -> bool {
    match expr {
        ClassExpr::Union { atoms, negated } => {
            let mut hit = atoms.iter().any(|a| atom_matches(a, hay, at, ch, prog));
            if *negated {
                hit = !hit;
            }
            hit
        }
        ClassExpr::Not(inner) => !class_expr_hit(inner, hay, at, ch, prog),
        ClassExpr::Or(a, b) => {
            class_expr_hit(a, hay, at, ch, prog) || class_expr_hit(b, hay, at, ch, prog)
        }
        ClassExpr::And(a, b) => {
            class_expr_hit(a, hay, at, ch, prog) && class_expr_hit(b, hay, at, ch, prog)
        }
        ClassExpr::Diff(a, b) => {
            class_expr_hit(a, hay, at, ch, prog) && !class_expr_hit(b, hay, at, ch, prog)
        }
        ClassExpr::SymDiff(a, b) => {
            class_expr_hit(a, hay, at, ch, prog) != class_expr_hit(b, hay, at, ch, prog)
        }
    }
}

fn atom_matches(atom: &ClassAtom, hay: &[u8], at: usize, ch: char, prog: &Program) -> bool {
    match atom {
        ClassAtom::Byte(b) => {
            if prog.ignore_case && b.is_ascii_alphabetic() {
                hay.get(at).map(|h| h.eq_ignore_ascii_case(b)).unwrap_or(false)
                    || (prog.unicode && fold_eq(ch, *b as char))
            } else {
                hay.get(at) == Some(b)
            }
        }
        ClassAtom::Range(a, b) => {
            let v = hay.get(at).copied().unwrap_or(0);
            if v >= *a && v <= *b {
                true
            } else if prog.ignore_case {
                let lo = v.to_ascii_lowercase();
                let hi = v.to_ascii_uppercase();
                (lo >= *a && lo <= *b) || (hi >= *a && hi <= *b)
            } else {
                false
            }
        }
        ClassAtom::Scalar(c) => {
            if prog.ignore_case {
                fold_eq(ch, *c)
            } else {
                ch == *c
            }
        }
        ClassAtom::Prop { name, negated } => {
            if let Some(rest) = name.strip_prefix("fold:") {
                let target = rest.chars().next().unwrap_or('\0');
                return fold_eq(ch, target);
            }
            if name == "notdigit" {
                return !atom_matches(&ClassAtom::Digit { unicode: prog.unicode }, hay, at, ch, prog);
            }
            if name == "notword" {
                return !is_word_char(ch, prog.unicode);
            }
            if name == "notspace" {
                return if prog.unicode {
                    !crate::ucd::is_space(ch as u32)
                } else {
                    !matches!(hay.get(at), Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
                };
            }
            if name == "wordboundary-as-class" {
                return false;
            }
            if let Some(rest) = name.strip_prefix("posix:") {
                let b = hay.get(at).copied().unwrap_or(0);
                return posix_byte(rest, b);
            }
            if let Some(rest) = name.strip_prefix("notposix:") {
                let b = hay.get(at).copied().unwrap_or(0);
                return !posix_byte(rest, b);
            }
            let hit = property(name, ch);
            if *negated {
                !hit
            } else {
                hit
            }
        }
        ClassAtom::Digit { unicode } => {
            if *unicode {
                crate::ucd::is_digit(ch as u32)
            } else {
                hay.get(at).map(|b| b.is_ascii_digit()).unwrap_or(false)
            }
        }
        ClassAtom::Word { unicode } => is_word_char(ch, *unicode),
        ClassAtom::Space { unicode } => {
            if *unicode {
                crate::ucd::is_space(ch as u32)
            } else {
                matches!(hay.get(at), Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c))
            }
        }
        ClassAtom::Any { dotall } => *dotall || ch != '\n',
    }
}

fn pike_find(prog: &Program, hay: &[u8], from: usize) -> Option<Span> {
    let nslots = (prog.captures * 2) as usize;
    let mut at = from;
    loop {
        if let Some(span) = pike_at(prog, hay, at, nslots) {
            return Some(span);
        }
        if at >= hay.len() {
            return None;
        }
        at += 1;
    }
}

fn pike_at(prog: &Program, hay: &[u8], start: usize, nslots: usize) -> Option<Span> {
    let mut clist: Vec<(u32, Vec<Option<usize>>)> = Vec::new();
    let mut nlist: Vec<(u32, Vec<Option<usize>>)> = Vec::new();
    let mut seen = vec![false; prog.ops.len()];
    let mut slots = vec![None; nslots.max(2)];
    slots[0] = Some(start);
    add_thread(prog, hay, start, prog.start, &slots, &mut clist, &mut seen);
    let mut best: Option<Span> = None;
    let mut pos = start;
    loop {
        seen.fill(false);
        nlist.clear();
        for (pc, caps) in clist.drain(..) {
            match &prog.ops[pc as usize] {
                Op::Match => {
                    let mut caps = caps;
                    if caps.len() > 1 {
                        caps[1] = Some(pos);
                    }
                    best = Some(span_from(&caps, start, pos));
                    // Leftmost-first: a match cuts lower-priority threads.
                    break;
                }
                Op::Char { atoms, negated, next } => {
                    if let Some(w) = class_matches(atoms, *negated, hay, pos, prog) {
                        let mut caps = caps;
                        let _ = w;
                        add_thread(prog, hay, pos + class_width(atoms, *negated, hay, pos, prog), *next, &caps, &mut nlist, &mut seen);
                    }
                }
                Op::ClassExpr { expr, next } => {
                    if let Some(w) = class_expr_matches(expr, hay, pos, prog) {
                        add_thread(prog, hay, pos + w, *next, &caps, &mut nlist, &mut seen);
                    }
                }
                _ => {}
            }
        }
        if pos >= hay.len() {
            break;
        }
        if nlist.is_empty() && best.is_some() {
            break;
        }
        let w = decode_scalar(hay, pos).map(|(_, w)| w).unwrap_or(1);
        pos += w.max(1);
        std::mem::swap(&mut clist, &mut nlist);
        if clist.is_empty() && best.is_some() {
            break;
        }
        if clist.is_empty() && pos > hay.len() {
            break;
        }
    }
    best
}

fn class_width(atoms: &[ClassAtom], negated: bool, hay: &[u8], pos: usize, prog: &Program) -> usize {
    class_matches(atoms, negated, hay, pos, prog).unwrap_or(1)
}

fn add_thread(
    prog: &Program,
    hay: &[u8],
    pos: usize,
    pc: u32,
    caps: &[Option<usize>],
    list: &mut Vec<(u32, Vec<Option<usize>>)>,
    seen: &mut [bool],
) {
    if pc as usize >= prog.ops.len() || seen[pc as usize] {
        return;
    }
    seen[pc as usize] = true;
    match &prog.ops[pc as usize] {
        Op::Jmp { next } => add_thread(prog, hay, pos, *next, caps, list, seen),
        Op::Split { a, b } => {
            add_thread(prog, hay, pos, *a, caps, list, seen);
            add_thread(prog, hay, pos, *b, caps, list, seen);
        }
        Op::Save { slot, next } => {
            let mut caps = caps.to_vec();
            if (*slot as usize) < caps.len() {
                caps[*slot as usize] = Some(pos);
            }
            add_thread(prog, hay, pos, *next, &caps, list, seen);
        }
        Op::AssertStart { abs, next } => {
            let ok = if *abs {
                pos == 0
            } else {
                pos == 0 || hay.get(pos.wrapping_sub(1)) == Some(&b'\n')
            };
            if ok {
                add_thread(prog, hay, pos, *next, caps, list, seen);
            }
        }
        Op::AssertEnd { abs, next } => {
            let ok = if *abs {
                pos == hay.len()
            } else {
                pos == hay.len() || hay.get(pos) == Some(&b'\n')
            };
            if ok {
                add_thread(prog, hay, pos, *next, caps, list, seen);
            }
        }
        Op::WordBound { neg, unicode, next } => {
            let before = prev_char(hay, pos).map(|c| is_word_char(c, *unicode)).unwrap_or(false);
            let after = decode_scalar(hay, pos)
                .map(|(c, _)| is_word_char(c, *unicode))
                .unwrap_or(false);
            if (before != after) != *neg {
                add_thread(prog, hay, pos, *next, caps, list, seen);
            }
        }
        Op::Look {
            prog: sub,
            start,
            behind,
            positive,
            next,
        } => {
            let hit = look_matches(prog, sub, *start, hay, pos, *behind);
            if hit == *positive {
                add_thread(prog, hay, pos, *next, caps, list, seen);
            }
        }
        Op::Backref { slot, next } => {
            if let Some((s, e)) = capture_range(caps, *slot) {
                let needle = &hay[s..e.min(hay.len())];
                if hay.get(pos..pos + needle.len()) == Some(needle) {
                    add_thread(prog, hay, pos + needle.len(), *next, caps, list, seen);
                    return;
                }
            }
            let _ = next;
        }
        Op::Possessive { body, max, next } => {
            let mut pos_now = pos;
            let mut taken = 0u32;
            loop {
                if max.map(|m| taken >= m).unwrap_or(false) {
                    break;
                }
                // Advance greedily without recording a backtrack point.
                if let Some(w) = possessive_step(prog, hay, pos_now, *body) {
                    if w == pos_now {
                        break;
                    }
                    pos_now = w;
                    taken += 1;
                } else {
                    break;
                }
            }
            add_thread(prog, hay, pos_now, *next, caps, list, seen);
        }
        Op::Char { .. } | Op::ClassExpr { .. } | Op::Match => list.push((pc, caps.to_vec())),
    }
}

fn possessive_step(prog: &Program, hay: &[u8], pos: usize, body: u32) -> Option<usize> {
    pcre_run_ops(prog, &prog.ops, body, hay, pos, hay.len())
}

fn capture_range(caps: &[Option<usize>], slot: u32) -> Option<(usize, usize)> {
    let s = caps.get((slot * 2) as usize).copied().flatten()?;
    let e = caps.get((slot * 2 + 1) as usize).copied().flatten()?;
    Some((s, e))
}

fn prev_char(hay: &[u8], pos: usize) -> Option<char> {
    if pos == 0 {
        return None;
    }
    let mut i = pos - 1;
    while i > 0 && hay[i] & 0b1100_0000 == 0b1000_0000 {
        i -= 1;
    }
    decode_scalar(hay, i).map(|(c, _)| c)
}

fn look_matches(prog: &Program, sub: &[Op], start: u32, hay: &[u8], pos: usize, behind: bool) -> bool {
    if behind {
        let mut i = pos;
        loop {
            let slice_start = i;
            if pcre_run_ops(prog, sub, start, hay, slice_start, pos).is_some() {
                return true;
            }
            if i == 0 {
                return false;
            }
            i -= 1;
            if pos - i > 256 {
                return false;
            }
        }
    } else {
        pcre_run_ops(prog, sub, start, hay, pos, hay.len()).is_some()
    }
}

fn span_from(caps: &[Option<usize>], start: usize, end: usize) -> Span {
    let mut groups = Vec::new();
    let n = caps.len() / 2;
    for i in 0..n {
        match (caps.get(i * 2).copied().flatten(), caps.get(i * 2 + 1).copied().flatten()) {
            (Some(s), Some(e)) => groups.push(Some((s, e))),
            _ => groups.push(None),
        }
    }
    if groups.is_empty() {
        groups.push(Some((start, end)));
    } else {
        groups[0] = Some((start, end));
    }
    Span {
        start,
        end,
        caps: groups,
    }
}

fn pcre_find(prog: &Program, hay: &[u8], from: usize) -> Option<Span> {
    let mut at = from;
    loop {
        if let Some((end, caps)) = pcre_run_caps(prog, hay, at) {
            return Some(span_from(&caps, at, end));
        }
        if at >= hay.len() {
            return None;
        }
        at += 1;
    }
}

fn pcre_run(prog: &Program, hay: &[u8], start: usize) -> Option<usize> {
    pcre_run_ops(prog, &prog.ops, prog.start, hay, start, hay.len())
}

fn pcre_run_caps(prog: &Program, hay: &[u8], start: usize) -> Option<(usize, Vec<Option<usize>>)> {
    let mut steps = 0u32;
    let mut caps = vec![None; (prog.captures * 2).max(2) as usize];
    if caps.len() >= 2 {
        caps[0] = Some(start);
    }
    let end = pcre_exec(
        prog,
        &prog.ops,
        prog.start,
        hay,
        start,
        hay.len(),
        &mut caps,
        &mut steps,
    )?;
    if caps.len() >= 2 {
        caps[1] = Some(end);
    }
    Some((end, caps))
}

fn pcre_run_ops(
    prog: &Program,
    ops: &[Op],
    start: u32,
    hay: &[u8],
    pos: usize,
    limit: usize,
) -> Option<usize> {
    let mut steps = 0u32;
    let mut caps = vec![None; (prog.captures * 2).max(2) as usize];
    pcre_exec(prog, ops, start, hay, pos, limit, &mut caps, &mut steps)
}

fn pcre_exec(
    prog: &Program,
    ops: &[Op],
    pc: u32,
    hay: &[u8],
    pos: usize,
    limit: usize,
    caps: &mut [Option<usize>],
    steps: &mut u32,
) -> Option<usize> {
    *steps += 1;
    if *steps > PCRE_STEP_BUDGET {
        return None;
    }
    if pc as usize >= ops.len() {
        return None;
    }
    match &ops[pc as usize] {
        Op::Match => Some(pos),
        Op::Jmp { next } => pcre_exec(prog, ops, *next, hay, pos, limit, caps, steps),
        Op::Split { a, b } => pcre_exec(prog, ops, *a, hay, pos, limit, caps, steps)
            .or_else(|| pcre_exec(prog, ops, *b, hay, pos, limit, caps, steps)),
        Op::Save { slot, next } => {
            let old = if (*slot as usize) < caps.len() {
                let o = caps[*slot as usize];
                caps[*slot as usize] = Some(pos);
                o
            } else {
                None
            };
            let got = pcre_exec(prog, ops, *next, hay, pos, limit, caps, steps);
            if got.is_none() && (*slot as usize) < caps.len() {
                caps[*slot as usize] = old;
            }
            got
        }
        Op::AssertStart { abs, next } => {
            let ok = if *abs {
                pos == 0
            } else {
                pos == 0 || hay.get(pos.wrapping_sub(1)) == Some(&b'\n')
            };
            if ok {
                pcre_exec(prog, ops, *next, hay, pos, limit, caps, steps)
            } else {
                None
            }
        }
        Op::AssertEnd { abs, next } => {
            let ok = if *abs {
                pos == hay.len() || pos == limit
            } else {
                pos == hay.len() || hay.get(pos) == Some(&b'\n')
            };
            if ok {
                pcre_exec(prog, ops, *next, hay, pos, limit, caps, steps)
            } else {
                None
            }
        }
        Op::WordBound { neg, unicode, next } => {
            let before = prev_char(hay, pos).map(|c| is_word_char(c, *unicode)).unwrap_or(false);
            let after = decode_scalar(hay, pos)
                .map(|(c, _)| is_word_char(c, *unicode))
                .unwrap_or(false);
            if (before != after) != *neg {
                pcre_exec(prog, ops, *next, hay, pos, limit, caps, steps)
            } else {
                None
            }
        }
        Op::Char { atoms, negated, next } => {
            if pos >= limit {
                return None;
            }
            let w = class_matches(atoms, *negated, hay, pos, prog)?;
            pcre_exec(prog, ops, *next, hay, pos + w, limit, caps, steps)
        }
        Op::ClassExpr { expr, next } => {
            if pos >= limit {
                return None;
            }
            let w = class_expr_matches(expr, hay, pos, prog)?;
            pcre_exec(prog, ops, *next, hay, pos + w, limit, caps, steps)
        }
        Op::Look {
            prog: sub,
            start,
            behind,
            positive,
            next,
        } => {
            let hit = look_matches(prog, sub, *start, hay, pos, *behind);
            if hit == *positive {
                pcre_exec(prog, ops, *next, hay, pos, limit, caps, steps)
            } else {
                None
            }
        }
        Op::Backref { slot, next } => {
            let (s, e) = capture_range(caps, *slot)?;
            let needle = hay.get(s..e)?;
            if hay.get(pos..pos + needle.len()) == Some(needle) {
                pcre_exec(prog, ops, *next, hay, pos + needle.len(), limit, caps, steps)
            } else {
                None
            }
        }
        Op::Possessive { body, max, next } => {
            let mut cur = pos;
            let mut taken = 0u32;
            loop {
                if max.map(|m| taken >= m).unwrap_or(false) {
                    break;
                }
                match pcre_exec(prog, ops, *body, hay, cur, limit, caps, steps) {
                    Some(n) if n > cur => {
                        cur = n;
                        taken += 1;
                    }
                    _ => break,
                }
            }
            pcre_exec(prog, ops, *next, hay, cur, limit, caps, steps)
        }
    }
}

pub fn expand_replace(repl: &str, hay: &[u8], span: &Span, names: &[(String, u32)]) -> Vec<u8> {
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
                    if let Ok(n) = name.parse::<u32>() {
                        push_cap(&mut out, hay, span, n);
                    } else if let Some((_, id)) = names.iter().find(|(n, _)| n == name) {
                        push_cap(&mut out, hay, span, *id);
                    }
                    i += 3 + end;
                    continue;
                }
            }
            if b[i + 1].is_ascii_digit() {
                let mut n = 0u32;
                let mut j = i + 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    n = n * 10 + (b[j] - b'0') as u32;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn prog(pat: &str, pcre: bool) -> Program {
        Program::compile(
            pat,
            &CompileOpts {
                ignore_case: false,
                unicode: true,
                multiline: false,
                dotall: false,
                pcre,
                dialect: Dialect::Default,
            },
        )
        .unwrap()
    }

    #[test]
    fn pike_ordered_alt_and_captures() {
        let p = prog(r"(a|ab)", false);
        let sp = p.find_at(b"ab", 0).unwrap();
        assert_eq!((sp.start, sp.end), (0, 1));
        let p = prog(r"(?P<y>\d{4})-(?<m>\d{2})-(?<d>\d{2})", false);
        let sp = p.find_at(b"dates: 2026-12-07!", 0).unwrap();
        assert_eq!((sp.start, sp.end), (7, 17));
        assert_eq!(&b"dates: 2026-12-07!"[sp.start..sp.end], b"2026-12-07");
        assert_eq!(sp.caps[1], Some((7, 11)));
    }

    #[test]
    fn pcre_lookaround_and_backref() {
        let p = prog(r"foo(?=bar)", true);
        assert!(p.is_match(b"foobar"));
        assert!(!p.is_match(b"foobaz"));
        let p = prog(r"(\w+)\s+\1", true);
        assert!(p.is_match(b"hello hello"));
        assert!(!p.is_match(b"hello world"));
        let p = prog(r"(?<w>\w+)\s+\k<w>", true);
        assert!(p.is_match(b"abc abc"));
    }

    #[test]
    fn posix_classes_and_unicode_scripts() {
        let p = prog(r"[[:digit:]]+", false);
        assert!(p.is_match(b"42"));
        assert!(!p.is_match(b"ab"));
        let p = prog(r"\p{Greek}+", false);
        assert!(p.is_match("αβ".as_bytes()));
        assert!(!p.is_match(b"ab"));
        let p = prog(r"\x41\u0042", false);
        assert!(p.is_match(b"AB"));
    }

    #[test]
    fn lazy_and_possessive_spans() {
        let p = prog(r"a.*?b", false);
        let sp = p.find_at(b"aXXbYY", 0).unwrap();
        assert_eq!(sp.end, 4);
        let p = prog(r"a*+a", true);
        assert!(!p.is_match(b"aa"));
        let greedy = prog(r"a{1,3}a", false);
        assert!(greedy.is_match(b"aaa"));
        let poss = prog(r"a{1,3}+a", false);
        assert!(!poss.is_match(b"aaa"));
        assert!(poss.is_match(b"aaaa"));
    }

    #[test]
    fn nested_class_set_operators() {
        let p = prog(r"[a-z&&[^aeiou]]", false);
        assert!(p.is_match(b"b"));
        assert!(!p.is_match(b"a"));
        assert!(!p.is_match(b"1"));
        let p = prog(r"[a-z--[aeiou]]", false);
        assert!(p.is_match(b"z"));
        assert!(!p.is_match(b"e"));
        let p = prog(r"[[abc]~~[bcd]]", false);
        assert!(p.is_match(b"a"));
        assert!(p.is_match(b"d"));
        assert!(!p.is_match(b"b"));
        let p = prog(r"[[ab][cd]]", false);
        assert!(p.is_match(b"a") && p.is_match(b"d") && !p.is_match(b"e"));
        let pcre = Program::compile(
            r"[a&&b]",
            &CompileOpts {
                ignore_case: false,
                unicode: true,
                multiline: false,
                dotall: false,
                pcre: true,
                dialect: Dialect::Default,
            },
        )
        .unwrap();
        assert!(pcre.is_match(b"a"));
        assert!(pcre.is_match(b"&"));
        assert!(pcre.is_match(b"b"));
        let rev = Program::compile(
            r"[a--b]",
            &CompileOpts {
                ignore_case: false,
                unicode: true,
                multiline: false,
                dotall: false,
                pcre: true,
                dialect: Dialect::Default,
            },
        )
        .unwrap();
        assert!(rev.is_match(b"-"));
        assert!(rev.is_match(b"a"));
        assert!(!rev.is_match(b"c"));
    }
}

fn push_cap(out: &mut Vec<u8>, hay: &[u8], span: &Span, n: u32) {
    if n == 0 {
        out.extend_from_slice(&hay[span.start..span.end]);
        return;
    }
    if let Some(Some((s, e))) = span.caps.get(n as usize) {
        if *e <= hay.len() && s <= e {
            out.extend_from_slice(&hay[*s..*e]);
        }
    }
}
