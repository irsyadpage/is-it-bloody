//! Unicode properties and simple case folds used by the ported regex engine.
//!
//! `-i` folds include the special cases `ſ` (U+017F) → `s`/`S` and `K` (U+212A) → `k`/`K`.

pub fn simple_fold(c: char) -> char {
    match c {
        '\u{017F}' => 's',
        '\u{212A}' => 'k',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

pub fn fold_eq(a: char, b: char) -> bool {
    simple_fold(a) == simple_fold(b)
}

pub fn fold_bytes_eq(hay: &[u8], needle: &[u8]) -> bool {
    let Ok(h) = std::str::from_utf8(hay) else {
        return hay.eq_ignore_ascii_case(needle);
    };
    let Ok(n) = std::str::from_utf8(needle) else {
        return false;
    };
    let mut hi = h.chars();
    let mut ni = n.chars();
    loop {
        match (hi.next(), ni.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) if fold_eq(a, b) => {}
            _ => return false,
        }
    }
}

pub fn ascii_fold_risk(needle: &[u8]) -> bool {
    needle.iter().any(|&b| matches!(b, b's' | b'S' | b'k' | b'K') || b >= 0x80)
}

pub fn is_word_char(c: char, unicode: bool) -> bool {
    if unicode {
        c.is_alphanumeric() || c == '_'
    } else {
        c.is_ascii_alphanumeric() || c == '_'
    }
}

pub fn decode_scalar(data: &[u8], at: usize) -> Option<(char, usize)> {
    if at >= data.len() {
        return None;
    }
    let b = data[at];
    if b < 0x80 {
        return Some((b as char, 1));
    }
    let width = utf8_width(b)?;
    if at + width > data.len() {
        return None;
    }
    let s = std::str::from_utf8(&data[at..at + width]).ok()?;
    let c = s.chars().next()?;
    Some((c, width))
}

fn utf8_width(b: u8) -> Option<usize> {
    if b & 0b1110_0000 == 0b1100_0000 {
        Some(2)
    } else if b & 0b1111_0000 == 0b1110_0000 {
        Some(3)
    } else if b & 0b1111_1000 == 0b1111_0000 {
        Some(4)
    } else {
        None
    }
}

pub fn property(name: &str, c: char) -> bool {
    let n = name.trim();
    match n {
        "L" | "Letter" => c.is_alphabetic(),
        "Lu" | "Uppercase_Letter" => c.is_uppercase(),
        "Ll" | "Lowercase_Letter" => c.is_lowercase(),
        "Lt" | "Titlecase_Letter" => c.is_uppercase() && c.is_lowercase(),
        "Lm" | "Modifier_Letter" => false,
        "Lo" | "Other_Letter" => c.is_alphabetic() && !c.is_uppercase() && !c.is_lowercase(),
        "M" | "Mark" => false,
        "N" | "Number" => c.is_numeric(),
        "Nd" | "Decimal_Number" | "Digit" => c.is_ascii_digit() || c.is_numeric() && !c.is_alphabetic(),
        "P" | "Punctuation" | "Punct" => c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace() && !c.is_control()),
        "S" | "Symbol" => false,
        "Z" | "Separator" => c.is_whitespace() && c != '\n' && c != '\r' && c != '\t',
        "C" | "Other" => c.is_control(),
        "White_Space" | "WSpace" | "Space" => c.is_whitespace(),
        "Alphabetic" | "Alpha" => c.is_alphabetic(),
        "Alnum" => c.is_alphanumeric(),
        "ASCII" | "Ascii" => c.is_ascii(),
        "Any" => true,
        "Greek" => ('\u{0370}'..='\u{03FF}').contains(&c) || ('\u{1F00}'..='\u{1FFF}').contains(&c),
        "Latin" => c.is_ascii_alphabetic()
            || ('\u{00C0}'..='\u{024F}').contains(&c)
            || ('\u{1E00}'..='\u{1EFF}').contains(&c),
        "Cyrillic" => ('\u{0400}'..='\u{04FF}').contains(&c),
        "Han" => ('\u{4E00}'..='\u{9FFF}').contains(&c),
        "Hiragana" => ('\u{3040}'..='\u{309F}').contains(&c),
        "Katakana" => ('\u{30A0}'..='\u{30FF}').contains(&c),
        "Arabic" => ('\u{0600}'..='\u{06FF}').contains(&c),
        "Hebrew" => ('\u{0590}'..='\u{05FF}').contains(&c),
        _ => {
            if let Some(rest) = n.strip_prefix("Is") {
                property(rest, c)
            } else {
                false
            }
        }
    }
}

pub fn find_folded(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(hay.len()));
    }
    if from >= hay.len() {
        return None;
    }
    let mut i = from;
    while i < hay.len() {
        if match_folded_at(hay, i, needle) {
            return Some(i);
        }
        i += 1;
        while i < hay.len() && hay[i] & 0b1100_0000 == 0b1000_0000 {
            i += 1;
        }
    }
    None
}

fn match_folded_at(hay: &[u8], at: usize, needle: &[u8]) -> bool {
    let mut hi = at;
    let mut ni = 0usize;
    while ni < needle.len() {
        let Some((nc, nw)) = decode_or_byte(needle, ni) else {
            return false;
        };
        let Some((hc, hw)) = decode_or_byte(hay, hi) else {
            return false;
        };
        if !fold_eq(hc, nc) {
            return false;
        }
        hi += hw;
        ni += nw;
    }
    true
}

fn decode_or_byte(data: &[u8], at: usize) -> Option<(char, usize)> {
    if let Some(v) = decode_scalar(data, at) {
        return Some(v);
    }
    if at < data.len() {
        Some((data[at] as char, 1))
    } else {
        None
    }
}
