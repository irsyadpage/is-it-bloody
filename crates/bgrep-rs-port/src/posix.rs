//! POSIX.1-2017 BRE and ERE parsers for the close-port regex engine.
//!
//! Blood `pkg/regex` compiles these dialects when `CompileOptions.dialect` is
//! `PosixBre` or `PosixEre`. Default `bgrep` never selects them; the ported
//! matcher still implements the same grammar so a pattern can reach it through
//! `CompileOpts.dialect` or `BGREP_REGEX_DIALECT=bre|ere`.

use crate::prog::{Ast, ClassAtom, CompileOpts};
use crate::unicode::decode_scalar;

const PAT_DEPTH: u32 = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrePos {
    Start,
    AfterCaret,
    Body,
}

pub fn parse(pattern: &str, bre: bool, opts: &CompileOpts) -> Result<(Ast, u32), String> {
    let mut p = PosixParser {
        bytes: pattern.as_bytes(),
        i: 0,
        cap: 1,
        unicode: opts.unicode,
        ignore_case: opts.ignore_case,
        multiline: opts.multiline,
        dotall: opts.dotall,
        bre,
        depth: 0,
    };
    let ast = if bre {
        p.parse_bre(BrePos::Start, false)?
    } else {
        p.parse_ere(false)?
    };
    if p.i != p.bytes.len() {
        return Err("trailing pattern bytes".into());
    }
    Ok((ast, p.cap))
}

struct PosixParser<'a> {
    bytes: &'a [u8],
    i: usize,
    cap: u32,
    unicode: bool,
    ignore_case: bool,
    multiline: bool,
    dotall: bool,
    bre: bool,
    depth: u32,
}

impl<'a> PosixParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.i).copied()
    }

    fn parse_bre(&mut self, mut pos: BrePos, in_group: bool) -> Result<Ast, String> {
        let mut parts = Vec::new();
        loop {
            let Some(b) = self.peek() else {
                if in_group {
                    return Err("a group needs `\\)`".into());
                }
                break;
            };
            if b == b'\\' && self.bytes.get(self.i + 1) == Some(&b')') {
                if !in_group {
                    return Err("an unmatched `\\)`".into());
                }
                self.i += 2;
                return Ok(concat(parts));
            }
            if b == b'\\' {
                if self.bytes.get(self.i + 1) == Some(&b'(') {
                    let g = self.parse_bre_group()?;
                    parts.push(self.quantify(g)?);
                    pos = BrePos::Body;
                    continue;
                }
                if self.bytes.get(self.i + 1) == Some(&b'{') {
                    return Err("a repetition bound has nothing before it to repeat".into());
                }
                if self.bytes.get(self.i + 1) == Some(&b'}') {
                    return Err("an unmatched `\\}`".into());
                }
                let atom = self.parse_escape_literal()?;
                parts.push(self.quantify(atom)?);
                pos = BrePos::Body;
                continue;
            }
            if b == b'^' && pos == BrePos::Start {
                self.i += 1;
                parts.push(Ast::Start {
                    abs: !self.multiline,
                });
                pos = BrePos::AfterCaret;
                continue;
            }
            if b == b'$' && self.bre_at_end() {
                self.i += 1;
                parts.push(Ast::End {
                    abs: !self.multiline,
                });
                pos = BrePos::Body;
                continue;
            }
            if b == b'*' && pos == BrePos::Body {
                return Err("a repetition has nothing before it to repeat".into());
            }
            let atom = self.parse_basic_atom()?;
            parts.push(self.quantify(atom)?);
            pos = BrePos::Body;
        }
        Ok(concat(parts))
    }

    fn parse_bre_group(&mut self) -> Result<Ast, String> {
        if self.depth + 1 >= PAT_DEPTH {
            return Err("groups nest too deep".into());
        }
        self.i += 2;
        self.depth += 1;
        let id = self.cap;
        self.cap += 1;
        let inner = self.parse_bre(BrePos::Start, true)?;
        self.depth -= 1;
        Ok(Ast::Group {
            inner: Box::new(inner),
            capture: Some(id),
            name: None,
        })
    }

    fn parse_ere(&mut self, in_group: bool) -> Result<Ast, String> {
        let mut arms = vec![self.parse_ere_concat(in_group)?];
        while self.peek() == Some(b'|') {
            self.i += 1;
            arms.push(self.parse_ere_concat(in_group)?);
        }
        if in_group {
            if self.peek() != Some(b')') {
                return Err("a group needs `)`".into());
            }
            self.i += 1;
        }
        if arms.len() == 1 {
            Ok(arms.pop().unwrap())
        } else {
            Ok(Ast::Alt(arms))
        }
    }

    fn parse_ere_concat(&mut self, in_group: bool) -> Result<Ast, String> {
        let mut parts = Vec::new();
        loop {
            let Some(b) = self.peek() else {
                if in_group {
                    return Err("a group needs `)`".into());
                }
                break;
            };
            if b == b'|' || (in_group && b == b')') {
                break;
            }
            if b == b')' && !in_group {
                // POSIX.1-2017 §9.4.3: unmatched `)` matches literally.
                self.i += 1;
                parts.push(self.quantify(self.literal_byte(b')'))?);
                continue;
            }
            if b == b'(' {
                let g = self.parse_ere_group()?;
                parts.push(self.quantify(g)?);
                continue;
            }
            if b == b'^' {
                self.i += 1;
                parts.push(Ast::Start {
                    abs: !self.multiline,
                });
                continue;
            }
            if b == b'$' {
                self.i += 1;
                parts.push(Ast::End {
                    abs: !self.multiline,
                });
                continue;
            }
            if matches!(b, b'*' | b'+' | b'?') {
                return Err("a repetition has nothing before it to repeat".into());
            }
            if b == b'{' {
                return Err("a repetition bound has nothing before it to repeat".into());
            }
            if b == b'}' {
                // Bare `}` outside a bound matches literally.
                self.i += 1;
                parts.push(self.quantify(self.literal_byte(b'}'))?);
                continue;
            }
            let atom = if b == b'\\' {
                self.parse_escape_literal()?
            } else {
                self.parse_basic_atom()?
            };
            parts.push(self.quantify(atom)?);
        }
        Ok(concat(parts))
    }

    fn parse_ere_group(&mut self) -> Result<Ast, String> {
        if self.depth + 1 >= PAT_DEPTH {
            return Err("groups nest too deep".into());
        }
        self.i += 1;
        if self.peek() == Some(b'?') {
            return Err("Perl/PCRE group extensions are not supported in POSIX dialect".into());
        }
        self.depth += 1;
        let id = self.cap;
        self.cap += 1;
        let inner = self.parse_ere(true)?;
        self.depth -= 1;
        Ok(Ast::Group {
            inner: Box::new(inner),
            capture: Some(id),
            name: None,
        })
    }

    fn parse_basic_atom(&mut self) -> Result<Ast, String> {
        match self.peek() {
            Some(b'[') => self.parse_posix_class(),
            Some(b'.') => {
                self.i += 1;
                Ok(Ast::Class {
                    atoms: vec![ClassAtom::Any { dotall: self.dotall }],
                    negated: false,
                })
            }
            Some(_) => self.parse_literal_scalar(),
            None => Err("unexpected end of pattern".into()),
        }
    }

    fn parse_escape_literal(&mut self) -> Result<Ast, String> {
        if self.i + 1 >= self.bytes.len() {
            return Err("trailing backslash".into());
        }
        let nb = self.bytes[self.i + 1];
        if nb.is_ascii_digit() && nb != b'0' {
            return Err("backreferences are not supported in POSIX dialect".into());
        }
        self.i += 1;
        self.parse_literal_scalar()
    }

    fn parse_literal_scalar(&mut self) -> Result<Ast, String> {
        let Some(b) = self.peek() else {
            return Err("unexpected end of pattern".into());
        };
        if b < 0x80 {
            self.i += 1;
            Ok(self.literal_byte(b))
        } else {
            let (c, w) = decode_scalar(self.bytes, self.i).ok_or("bad utf-8 in pattern")?;
            self.i += w;
            Ok(self.literal_scalar(c))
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
                atoms: vec![
                    ClassAtom::Scalar(c),
                    ClassAtom::Prop {
                        name: format!("fold:{c}"),
                        negated: false,
                    },
                ],
                negated: false,
            }
        } else {
            Ast::Class {
                atoms: vec![ClassAtom::Scalar(c)],
                negated: false,
            }
        }
    }

    fn quantify(&mut self, atom: Ast) -> Result<Ast, String> {
        let Some(b) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = if b == b'*' {
            self.i += 1;
            (0, None)
        } else if !self.bre && b == b'+' {
            self.i += 1;
            (1, None)
        } else if !self.bre && b == b'?' {
            self.i += 1;
            (0, Some(1))
        } else if self.bre && b == b'\\' && self.bytes.get(self.i + 1) == Some(&b'{') {
            self.parse_bounds(true)?
        } else if !self.bre && b == b'{' {
            self.parse_bounds(false)?
        } else {
            return Ok(atom);
        };
        if let Some(next) = self.peek() {
            let stacked = next == b'*'
                || (!self.bre && matches!(next, b'+' | b'?' | b'{'))
                || (self.bre && next == b'\\' && self.bytes.get(self.i + 1) == Some(&b'{'));
            if stacked {
                return Err("stacked quantifiers are not supported in POSIX dialect".into());
            }
            if !self.bre && matches!(next, b'?' | b'+') {
                return Err("stacked quantifiers are not supported in POSIX dialect".into());
            }
        }
        Ok(Ast::Repeat {
            inner: Box::new(atom),
            min,
            max,
            greedy: true,
            possessive: false,
        })
    }

    fn parse_bounds(&mut self, bre: bool) -> Result<(u32, Option<u32>), String> {
        let delim = if bre { 2 } else { 1 };
        self.i += delim;
        let min = self.parse_decimal()?.ok_or("a repetition bound needs a number")?;
        if self.at_bound_end(bre) {
            self.i += delim;
            return Ok((min, Some(min)));
        }
        if self.peek() != Some(b',') {
            return Err("a repetition bound needs a closing delimiter".into());
        }
        self.i += 1;
        let max = if self.at_bound_end(bre) {
            None
        } else {
            let hi = self
                .parse_decimal()?
                .ok_or("a repetition bound needs a number")?;
            if !self.at_bound_end(bre) {
                return Err("a repetition bound needs a closing delimiter".into());
            }
            Some(hi)
        };
        self.i += delim;
        if let Some(m) = max {
            if m < min {
                return Err("a repetition bound ends before it starts".into());
            }
        }
        Ok((min, max))
    }

    fn at_bound_end(&self, bre: bool) -> bool {
        if bre {
            self.peek() == Some(b'\\') && self.bytes.get(self.i + 1) == Some(&b'}')
        } else {
            self.peek() == Some(b'}')
        }
    }

    fn parse_decimal(&mut self) -> Result<Option<u32>, String> {
        let start = self.i;
        let mut n = 0u32;
        while let Some(b) = self.peek() {
            if !b.is_ascii_digit() {
                break;
            }
            n = n
                .checked_mul(10)
                .and_then(|v| v.checked_add((b - b'0') as u32))
                .ok_or("number too big in {} quantifier")?;
            self.i += 1;
        }
        if self.i == start {
            Ok(None)
        } else {
            Ok(Some(n))
        }
    }

    fn bre_at_end(&self) -> bool {
        let next = self.i + 1;
        next >= self.bytes.len()
            || (next + 1 < self.bytes.len()
                && self.bytes[next] == b'\\'
                && self.bytes[next + 1] == b')')
    }

    fn parse_posix_class(&mut self) -> Result<Ast, String> {
        self.i += 1;
        let mut negated = false;
        if self.peek() == Some(b'^') {
            negated = true;
            self.i += 1;
        }
        let mut atoms = Vec::new();
        let mut first = true;
        loop {
            let Some(b) = self.peek() else {
                return Err("an unclosed character class".into());
            };
            if b == b']' && !first {
                self.i += 1;
                if atoms.is_empty() {
                    return Err("empty class".into());
                }
                return Ok(Ast::Class { atoms, negated });
            }
            let start = self.parse_posix_class_item()?;
            first = false;
            if self.peek() == Some(b'-')
                && self.bytes.get(self.i + 1).copied() != Some(b']')
                && self.i + 1 < self.bytes.len()
            {
                if !matches!(start, ClassAtom::Byte(_) | ClassAtom::Scalar(_)) {
                    return Err("a class range needs one scalar on each side, in order".into());
                }
                self.i += 1;
                let end = self.parse_posix_class_item()?;
                match (start, end) {
                    (ClassAtom::Byte(a), ClassAtom::Byte(b)) if a <= b => {
                        atoms.push(ClassAtom::Range(a, b));
                    }
                    (ClassAtom::Scalar(a), ClassAtom::Scalar(b)) if a <= b => {
                        for c in (a as u32)..=(b as u32) {
                            if let Some(ch) = char::from_u32(c) {
                                atoms.push(ClassAtom::Scalar(ch));
                            }
                        }
                    }
                    (ClassAtom::Byte(a), ClassAtom::Scalar(b)) if (a as u32) <= (b as u32) => {
                        for c in (a as u32)..=(b as u32) {
                            if let Some(ch) = char::from_u32(c) {
                                if ch.is_ascii() {
                                    atoms.push(ClassAtom::Byte(ch as u8));
                                } else {
                                    atoms.push(ClassAtom::Scalar(ch));
                                }
                            }
                        }
                    }
                    _ => {
                        return Err("a class range needs one scalar on each side, in order".into());
                    }
                }
            } else {
                atoms.push(start);
            }
        }
    }

    fn parse_posix_class_item(&mut self) -> Result<ClassAtom, String> {
        let Some(b) = self.peek() else {
            return Err("an unclosed character class".into());
        };
        if b == b'[' && self.i + 1 < self.bytes.len() {
            let kind = self.bytes[self.i + 1];
            if kind == b'.' || kind == b'=' {
                return Err(if kind == b'.' {
                    "collating symbols are not supported".into()
                } else {
                    "equivalence classes are not supported".into()
                });
            }
            if kind == b':' {
                let mut j = self.i + 2;
                if self.bytes.get(j) == Some(&b'^') {
                    return Err("negated POSIX character classes `[:^...:]` are not supported".into());
                }
                let start = j;
                while j + 1 < self.bytes.len()
                    && !(self.bytes[j] == b':' && self.bytes[j + 1] == b']')
                {
                    j += 1;
                }
                if j + 1 >= self.bytes.len() {
                    return Err("an unclosed POSIX character class".into());
                }
                let name = std::str::from_utf8(&self.bytes[start..j]).unwrap_or("");
                if !matches!(
                    name,
                    "alnum"
                        | "alpha"
                        | "ascii"
                        | "blank"
                        | "cntrl"
                        | "digit"
                        | "graph"
                        | "lower"
                        | "print"
                        | "punct"
                        | "space"
                        | "upper"
                        | "word"
                        | "xdigit"
                ) {
                    return Err("unknown POSIX character class".into());
                }
                self.i = j + 2;
                return Ok(posix_atom(name, self.unicode));
            }
        }
        // Backslash is literal inside POSIX brackets.
        if b < 0x80 {
            self.i += 1;
            Ok(ClassAtom::Byte(b))
        } else {
            let (c, w) = decode_scalar(self.bytes, self.i).ok_or("bad utf-8 class")?;
            self.i += w;
            Ok(ClassAtom::Scalar(c))
        }
    }
}

fn concat(parts: Vec<Ast>) -> Ast {
    match parts.len() {
        0 => Ast::Empty,
        1 => parts.into_iter().next().unwrap(),
        _ => Ast::Concat(parts),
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
        other => ClassAtom::Prop {
            name: format!("posix:{other}"),
            negated: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use crate::prog::{CompileOpts, Dialect, Program};

    fn opts(dialect: Dialect) -> CompileOpts {
        CompileOpts {
            ignore_case: false,
            unicode: true,
            multiline: false,
            dotall: false,
            pcre: false,
            dialect,
        }
    }

    fn compile(pat: &str, dialect: Dialect) -> Program {
        Program::compile(pat, &opts(dialect)).unwrap()
    }

    fn refused(pat: &str, dialect: Dialect) -> bool {
        Program::compile(pat, &opts(dialect)).is_err()
    }

    fn full_match(p: &Program, hay: &[u8]) -> bool {
        match p.find_at(hay, 0) {
            Some(sp) => sp.start == 0 && sp.end == hay.len(),
            None => false,
        }
    }

    #[test]
    fn posix_bre_literals_groups_and_bounds() {
        let lit = compile("a+b?c|d(e){1,2}", Dialect::PosixBre);
        assert!(lit.is_match(b"a+b?c|d(e){1,2}"));
        assert!(!lit.is_match(b"aaabc"));
        let grp = compile(r"\(ab\)\(cd\)", Dialect::PosixBre);
        let sp = grp.find_at(b"xxabcdyy", 0).unwrap();
        assert_eq!(&b"xxabcdyy"[sp.start..sp.end], b"abcd");
        assert_eq!(sp.caps[1], Some((2, 4)));
        assert_eq!(sp.caps[2], Some((4, 6)));
        let b = compile(r"a\{2\}", Dialect::PosixBre);
        assert!(!full_match(&b, b"a") && full_match(&b, b"aa") && !full_match(&b, b"aaa"));
        let star = compile("*a", Dialect::PosixBre);
        assert!(star.is_match(b"*a") && !star.is_match(b"aa"));
        let mid = compile("a^b", Dialect::PosixBre);
        assert!(mid.is_match(b"a^b") && !mid.is_match(b"ab"));
        assert!(refused(r"\(a\)\1", Dialect::PosixBre));
        assert!(refused("a**", Dialect::PosixBre));
    }

    #[test]
    fn posix_ere_grammar_and_errors() {
        let m = compile("(ab|cd)+e?f{2}g{1,2}h{2,}", Dialect::PosixEre);
        assert!(full_match(&m, b"abcdffgghh"));
        assert!(full_match(&m, b"abeffghhh"));
        let mid = compile("a^b", Dialect::PosixEre);
        assert!(!mid.is_match(b"a^b") && !mid.is_match(b"ab"));
        let d = compile(r"\d", Dialect::PosixEre);
        assert!(!d.is_match(b"5") && d.is_match(b"d"));
        let unmatched = compile("a)", Dialect::PosixEre);
        assert!(unmatched.is_match(b"a)"));
        assert!(refused("(?:a)", Dialect::PosixEre));
        assert!(refused("a*?", Dialect::PosixEre));
        assert!(refused("*", Dialect::PosixEre));
        assert!(refused(r"(a)\1", Dialect::PosixEre));
    }

    #[test]
    fn posix_bracket_expressions() {
        for dialect in [Dialect::PosixBre, Dialect::PosixEre] {
            let bs = compile(r"[\d]", dialect);
            assert!(bs.is_match(b"\\") && bs.is_match(b"d") && !bs.is_match(b"5"));
            let lead = compile("[]a]", dialect);
            assert!(lead.is_match(b"]") && lead.is_match(b"a"));
            let nest = compile("[[a]", dialect);
            assert!(nest.is_match(b"[") && nest.is_match(b"a"));
            let and = compile("[a&&b]", dialect);
            assert!(and.is_match(b"a") && and.is_match(b"&") && and.is_match(b"b"));
            let dig = compile("[[:digit:]]", dialect);
            assert!(dig.is_match(b"7") && !dig.is_match(b"a"));
            assert!(refused("[a--b]", dialect));
            assert!(refused("[[:^digit:]]", dialect));
            assert!(refused("[[.ch.]]", dialect));
        }
    }
}
