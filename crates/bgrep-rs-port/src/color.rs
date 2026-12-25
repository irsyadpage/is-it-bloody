//! `--colors` role specs and ANSI painting, matching Blood/rg defaults.

use crate::cli::Cli;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TermColor {
    None,
    Ansi { code: u8 },
    Ansi256 { code: u8 },
    Rgb { r: u8, g: u8, b: u8 },
}

#[derive(Clone, Copy, Debug)]
pub struct ColorSpec {
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub intense: bool,
}

impl ColorSpec {
    pub fn empty() -> Self {
        Self {
            fg: TermColor::None,
            bg: TermColor::None,
            bold: false,
            italic: false,
            underline: false,
            intense: false,
        }
    }

    pub fn is_empty(self) -> bool {
        matches!(self.fg, TermColor::None)
            && matches!(self.bg, TermColor::None)
            && !self.bold
            && !self.italic
            && !self.underline
    }

    pub fn default_path() -> Self {
        Self {
            fg: TermColor::Ansi { code: 5 },
            ..Self::empty()
        }
    }

    pub fn default_line() -> Self {
        Self {
            fg: TermColor::Ansi { code: 2 },
            ..Self::empty()
        }
    }

    pub fn default_match() -> Self {
        Self {
            fg: TermColor::Ansi { code: 1 },
            bold: true,
            ..Self::empty()
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ColorSpecs {
    pub path: ColorSpec,
    pub line: ColorSpec,
    pub column: ColorSpec,
    pub matched: ColorSpec,
    pub highlight: ColorSpec,
}

impl Default for ColorSpecs {
    fn default() -> Self {
        Self {
            path: ColorSpec::default_path(),
            line: ColorSpec::default_line(),
            column: ColorSpec::empty(),
            matched: ColorSpec::default_match(),
            highlight: ColorSpec::empty(),
        }
    }
}

pub fn apply_color_spec(specs: &mut ColorSpecs, val: &str) -> Result<(), String> {
    if val.is_empty() {
        return Err("bgrep: error parsing flag --colors: invalid empty color spec".into());
    }
    let Some((role, rest)) = val.split_once(':') else {
        return Err(format!(
            "bgrep: error parsing flag --colors: unrecognized color spec '{val}'"
        ));
    };
    match role {
        "path" => apply_role_spec(&mut specs.path, rest, val),
        "line" => apply_role_spec(&mut specs.line, rest, val),
        "column" => apply_role_spec(&mut specs.column, rest, val),
        "match" => apply_role_spec(&mut specs.matched, rest, val),
        "highlight" => apply_role_spec(&mut specs.highlight, rest, val),
        _ => Err(format!(
            "bgrep: error parsing flag --colors: unrecognized output type '{role}'"
        )),
    }
}

fn apply_role_spec(spec: &mut ColorSpec, rest: &str, raw: &str) -> Result<(), String> {
    if rest == "none" {
        *spec = ColorSpec::empty();
        return Ok(());
    }
    let Some((attr, arg)) = rest.split_once(':') else {
        return Err(format!(
            "bgrep: error parsing flag --colors: unrecognized color spec '{raw}'"
        ));
    };
    if arg.is_empty() || arg.contains(':') {
        return Err(format!(
            "bgrep: error parsing flag --colors: unrecognized color spec '{raw}'"
        ));
    }
    match attr {
        "fg" => spec.fg = parse_term_color(arg, raw)?,
        "bg" => spec.bg = parse_term_color(arg, raw)?,
        "style" => match arg {
            "bold" => spec.bold = true,
            "nobold" => spec.bold = false,
            "intense" => spec.intense = true,
            "nointense" => spec.intense = false,
            "underline" => spec.underline = true,
            "nounderline" => spec.underline = false,
            "italic" => spec.italic = true,
            "noitalic" => spec.italic = false,
            _ => {
                return Err(format!(
                    "bgrep: error parsing flag --colors: unrecognized style attribute '{arg}'"
                ))
            }
        },
        _ => {
            return Err(format!(
                "bgrep: error parsing flag --colors: unrecognized attribute '{attr}'"
            ))
        }
    }
    Ok(())
}

fn parse_term_color(arg: &str, raw: &str) -> Result<TermColor, String> {
    Ok(match arg {
        "black" => TermColor::Ansi { code: 0 },
        "red" => TermColor::Ansi { code: 1 },
        "green" => TermColor::Ansi { code: 2 },
        "yellow" => TermColor::Ansi { code: 3 },
        "blue" => TermColor::Ansi { code: 4 },
        "magenta" => TermColor::Ansi { code: 5 },
        "cyan" => TermColor::Ansi { code: 6 },
        "white" => TermColor::Ansi { code: 7 },
        _ if arg.contains(',') => {
            let parts: Vec<&str> = arg.split(',').collect();
            if parts.len() != 3 {
                return Err(format!(
                    "bgrep: error parsing flag --colors: invalid RGB color in '{raw}'"
                ));
            }
            let r = parse_color_u8(parts[0]).ok_or_else(|| {
                format!("bgrep: error parsing flag --colors: invalid RGB color in '{raw}'")
            })?;
            let g = parse_color_u8(parts[1]).ok_or_else(|| {
                format!("bgrep: error parsing flag --colors: invalid RGB color in '{raw}'")
            })?;
            let b = parse_color_u8(parts[2]).ok_or_else(|| {
                format!("bgrep: error parsing flag --colors: invalid RGB color in '{raw}'")
            })?;
            TermColor::Rgb { r, g, b }
        }
        _ if arg.as_bytes().first().map(|b| b.is_ascii_digit()).unwrap_or(false) => {
            let n = parse_color_u8(arg).ok_or_else(|| {
                format!("bgrep: error parsing flag --colors: unrecognized ansi256 color '{arg}'")
            })?;
            TermColor::Ansi256 { code: n }
        }
        _ => {
            return Err(format!(
                "bgrep: error parsing flag --colors: unrecognized color name '{arg}'"
            ))
        }
    })
}

fn parse_color_u8(text: &str) -> Option<u8> {
    if text.is_empty() {
        return None;
    }
    if text.len() >= 3 && text.as_bytes()[0] == b'0' && (text.as_bytes()[1] == b'x' || text.as_bytes()[1] == b'X')
    {
        return u8::from_str_radix(&text[2..], 16).ok();
    }
    text.parse().ok()
}

pub fn push_color_open(out: &mut Vec<u8>, spec: ColorSpec) {
    out.extend_from_slice(b"\x1b[0m");
    if spec.bold {
        out.extend_from_slice(b"\x1b[1m");
    }
    if spec.italic {
        out.extend_from_slice(b"\x1b[3m");
    }
    if spec.underline {
        out.extend_from_slice(b"\x1b[4m");
    }
    push_term_color(out, spec.fg, true, spec.intense);
    push_term_color(out, spec.bg, false, spec.intense);
}

fn push_term_color(out: &mut Vec<u8>, col: TermColor, fg: bool, intense: bool) {
    match col {
        TermColor::None => {}
        TermColor::Ansi { code } => {
            if intense {
                out.extend_from_slice(if fg { b"\x1b[38;5;" } else { b"\x1b[48;5;" });
                out.extend_from_slice((code + 8).to_string().as_bytes());
                out.push(b'm');
            } else {
                out.extend_from_slice(if fg { b"\x1b[3" } else { b"\x1b[4" });
                out.push(b'0' + code);
                out.push(b'm');
            }
        }
        TermColor::Ansi256 { code } => {
            out.extend_from_slice(if fg { b"\x1b[38;5;" } else { b"\x1b[48;5;" });
            out.extend_from_slice(code.to_string().as_bytes());
            out.push(b'm');
        }
        TermColor::Rgb { r, g, b } => {
            out.extend_from_slice(if fg { b"\x1b[38;2;" } else { b"\x1b[48;2;" });
            out.extend_from_slice(format!("{r};{g};{b}").as_bytes());
            out.push(b'm');
        }
    }
}

pub fn push_reset(out: &mut Vec<u8>) {
    out.extend_from_slice(b"\x1b[0m");
}

pub fn push_path(out: &mut Vec<u8>, path: &str, cli: &Cli) {
    let link = cli.color_enabled() && cli.hyperlink;
    if link {
        out.extend_from_slice(b"\x1b]8;;file://");
        for &b in path.as_bytes() {
            push_osc8_url_byte(out, b);
        }
        out.extend_from_slice(b"\x1b\\");
    }
    if cli.color_enabled() {
        push_color_open(out, cli.colors.path);
    }
    out.extend_from_slice(path.as_bytes());
    if cli.color_enabled() {
        push_reset(out);
    }
    if link {
        out.extend_from_slice(b"\x1b]8;;\x1b\\");
    }
}

fn push_osc8_url_byte(out: &mut Vec<u8>, b: u8) {
    if b.is_ascii_alphanumeric()
        || matches!(b, b'/' | b':' | b'-' | b'.' | b'_' | b'~')
    {
        out.push(b);
    } else if b == b'\\' {
        out.push(b'/');
    } else {
        out.push(b'%');
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0xf) as usize]);
    }
}

pub fn paint_line(cli: &Cli, line: &[u8], spans: &[(usize, usize)]) -> Vec<u8> {
    if !cli.color_enabled() {
        return line.to_vec();
    }
    let mut out = Vec::new();
    if !cli.colors.highlight.is_empty() {
        push_color_open(&mut out, cli.colors.highlight);
    }
    if spans.is_empty() || cli.colors.matched.is_empty() {
        out.extend_from_slice(line);
        if !cli.colors.highlight.is_empty() {
            push_reset(&mut out);
        }
        return out;
    }
    let mut at = 0usize;
    for &(start, end) in spans {
        if start > at && start <= line.len() {
            out.extend_from_slice(&line[at..start]);
        }
        if start < line.len() {
            if !cli.colors.highlight.is_empty() {
                push_reset(&mut out);
            }
            push_color_open(&mut out, cli.colors.matched);
            let end = end.min(line.len()).max(start);
            out.extend_from_slice(&line[start..end]);
            push_reset(&mut out);
            if !cli.colors.highlight.is_empty() {
                push_color_open(&mut out, cli.colors.highlight);
            }
            at = end;
        }
    }
    if at < line.len() {
        out.extend_from_slice(&line[at..]);
    }
    if !cli.colors.highlight.is_empty() {
        push_reset(&mut out);
    }
    out
}

pub fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(
            c,
            '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '\\'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
