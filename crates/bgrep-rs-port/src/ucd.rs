//! Unicode 16.0.0 property, script, and case-fold tables from Blood `pkg/regex/ucd`.

use crate::ucd_tables::{
    AGE_ALIASES, BINARY_ALIASES, SCRIPTS, UCD_AGE, UCD_DIGIT, UCD_FOLD, UCD_GC, UCD_PCRE_GRAPH,
    UCD_PCRE_PRINT, UCD_SPACE, UCD_WORD,
};

fn vdigit(b: u8) -> u64 {
    if b >= b'0' && b <= b'9' {
        ((b - b'0') as u64) << 1
    } else if b >= b'A' && b <= b'V' {
        ((b - 55) as u64) << 1
    } else if b >= b'a' && b <= b'z' {
        (((b - b'a') as u64) << 1) | 1
    } else if b >= b'W' && b <= b'Z' {
        (((b - 61) as u64) << 1) | 1
    } else if b == b'+' {
        (30 << 1) | 1
    } else {
        (31 << 1) | 1
    }
}

fn var_u(s: &[u8], at: &mut usize) -> u64 {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if *at >= s.len() {
            break;
        }
        let raw = vdigit(s[*at]);
        *at += 1;
        val |= (raw >> 1) << shift;
        if raw & 1 == 0 {
            break;
        }
        shift += 5;
    }
    val
}

fn var_s(s: &[u8], at: &mut usize) -> i64 {
    let z = var_u(s, at);
    if z & 1 == 0 {
        (z >> 1) as i64
    } else {
        -(((z >> 1) + 1) as i64)
    }
}

pub fn decode_ranges(s: &str) -> Vec<(u32, u32)> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut at = 0usize;
    let mut prev = 0u64;
    while at < bytes.len() {
        let gap = var_u(bytes, &mut at);
        let span = var_u(bytes, &mut at);
        let lo = prev + gap;
        let hi = lo + span;
        out.push((lo as u32, (hi + 1) as u32));
        prev = hi + 1;
    }
    out
}

fn in_ranges(ranges: &[(u32, u32)], c: u32) -> bool {
    ranges.binary_search_by(|&(lo, hi)| {
        if c < lo {
            std::cmp::Ordering::Greater
        } else if c >= hi {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    }).is_ok()
}

fn table_has(encoded: &str, c: u32) -> bool {
    in_ranges(&decode_ranges(encoded), c)
}

pub fn normalize_prop_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| *c != '_' && *c != '-' && *c != ' ')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_prefix_len(raw: &str) -> usize {
    let mut seen = 0usize;
    let mut after_s = 0usize;
    let mut rest = 0usize;
    for (i, b) in raw.bytes().enumerate() {
        if b == b'=' || b == b':' {
            return 0;
        }
        if b == b'_' || b == b'-' || b == b' ' {
            continue;
        }
        if seen == 0 {
            if b.to_ascii_lowercase() != b'i' {
                return 0;
            }
        } else if seen == 1 {
            if b.to_ascii_lowercase() != b's' {
                return 0;
            }
            after_s = i + 1;
        } else {
            rest += 1;
        }
        seen += 1;
    }
    if seen >= 3 && rest > 0 {
        after_s
    } else {
        0
    }
}

fn gc_mask_short(name: &str) -> u64 {
    match name {
        "L" | "l" => 0x0000_001F,
        "M" | "m" => 0x0000_00E0,
        "N" | "n" => 0x0000_0700,
        "P" | "p" => 0x0003_F800,
        "S" | "s" => 0x003C_0000,
        "Z" | "z" => 0x01C0_0000,
        "C" | "c" => 0x3E00_0000,
        "Lu" | "lu" => 1 << 0,
        "Ll" | "ll" => 1 << 1,
        "Lt" | "lt" => 1 << 2,
        "Lm" | "lm" => 1 << 3,
        "Lo" | "lo" => 1 << 4,
        "LC" | "lc" | "L&" | "l&" => 0x0000_0007,
        "Mn" | "mn" => 1 << 5,
        "Mc" | "mc" => 1 << 6,
        "Me" | "me" => 1 << 7,
        "Nd" | "nd" => 1 << 8,
        "Nl" | "nl" => 1 << 9,
        "No" | "no" => 1 << 10,
        "Pc" | "pc" => 1 << 11,
        "Pd" | "pd" => 1 << 12,
        "Ps" | "ps" => 1 << 13,
        "Pe" | "pe" => 1 << 14,
        "Pi" | "pi" => 1 << 15,
        "Pf" | "pf" => 1 << 16,
        "Po" | "po" => 1 << 17,
        "Sm" | "sm" => 1 << 18,
        "Sc" | "sc" => 1 << 19,
        "Sk" | "sk" => 1 << 20,
        "So" | "so" => 1 << 21,
        "Zs" | "zs" => 1 << 22,
        "Zl" | "zl" => 1 << 23,
        "Zp" | "zp" => 1 << 24,
        "Cc" | "cc" => 1 << 25,
        "Cf" | "cf" => 1 << 26,
        "Cs" | "cs" => 1 << 27,
        "Co" | "co" => 1 << 28,
        "Cn" | "cn" => 1 << 29,
        _ => 0,
    }
}

fn gc_mask_long(raw: &str) -> u64 {
    let mut start = 0usize;
    if let Some(sep) = raw.find(['=', ':']) {
        let key = normalize_prop_name(&raw[..sep]);
        if key != "gc" && key != "generalcategory" {
            return 0;
        }
        start = sep + 1;
    }
    let n = normalize_prop_name(&raw[start..]);
    match n.as_str() {
        "l" | "letter" => 0x0000_001F,
        "lc" | "l&" | "casedletter" => 0x0000_0007,
        "lu" | "uppercaseletter" => 1 << 0,
        "ll" | "lowercaseletter" => 1 << 1,
        "lt" | "titlecaseletter" => 1 << 2,
        "lm" | "modifierletter" => 1 << 3,
        "lo" | "otherletter" => 1 << 4,
        "m" | "mark" | "combiningmark" => 0x0000_00E0,
        "mn" | "nonspacingmark" => 1 << 5,
        "mc" | "spacingmark" => 1 << 6,
        "me" | "enclosingmark" => 1 << 7,
        "n" | "number" => 0x0000_0700,
        "nd" | "decimalnumber" | "digit" => 1 << 8,
        "nl" | "letternumber" => 1 << 9,
        "no" | "othernumber" => 1 << 10,
        "p" | "punctuation" | "punct" => 0x0003_F800,
        "pc" | "connectorpunctuation" => 1 << 11,
        "pd" | "dashpunctuation" => 1 << 12,
        "ps" | "openpunctuation" => 1 << 13,
        "pe" | "closepunctuation" => 1 << 14,
        "pi" | "initialpunctuation" => 1 << 15,
        "pf" | "finalpunctuation" => 1 << 16,
        "po" | "otherpunctuation" => 1 << 17,
        "s" | "symbol" => 0x003C_0000,
        "sm" | "mathsymbol" => 1 << 18,
        "sc" | "currencysymbol" => 1 << 19,
        "sk" | "modifiersymbol" => 1 << 20,
        "so" | "othersymbol" => 1 << 21,
        "z" | "separator" => 0x01C0_0000,
        "zs" | "spaceseparator" => 1 << 22,
        "zl" | "lineseparator" => 1 << 23,
        "zp" | "paragraphseparator" => 1 << 24,
        "c" | "other" => 0x3E00_0000,
        "cc" | "control" | "cntrl" => 1 << 25,
        "cf" | "format" => 1 << 26,
        "cs" | "surrogate" => 1 << 27,
        "co" | "privateuse" => 1 << 28,
        "cn" | "unassigned" => 1 << 29,
        _ => gc_mask_short(&raw[start..]),
    }
}

fn gc_has(mask: u64, c: u32) -> bool {
    if mask == 0 {
        return false;
    }
    let bytes = UCD_GC.as_bytes();
    let mut at = 0usize;
    let mut prev = 0u64;
    let want_cn = mask & (1 << 29) != 0;
    while at < bytes.len() {
        let gap = var_u(bytes, &mut at);
        let span = var_u(bytes, &mut at);
        if at >= bytes.len() {
            break;
        }
        let cid = vdigit(bytes[at]) >> 1;
        at += 1;
        let lo = prev + gap;
        let hi = lo + span + 1;
        if want_cn && c as u64 >= prev && (c as u64) < lo {
            return true;
        }
        if (mask & (1 << cid)) != 0 && (c as u64) >= lo && (c as u64) < hi {
            return true;
        }
        prev = hi;
    }
    want_cn && (c as u64) >= prev && (c as u64) < 1_114_112
}

fn script_table(norm: &str, scx: bool) -> Option<&'static str> {
    for &(long, code, table, ext) in SCRIPTS {
        if normalize_prop_name(long) == norm || normalize_prop_name(code) == norm {
            return Some(if scx { ext } else { table });
        }
    }
    None
}

fn binary_table(norm: &str) -> Option<&'static str> {
    for &(alias, table) in BINARY_ALIASES {
        if alias == norm {
            return Some(table);
        }
    }
    None
}

fn age_want(raw: &str) -> Option<usize> {
    let sep = raw.find(['=', ':'])?;
    if normalize_prop_name(&raw[..sep]) != "age" {
        return None;
    }
    let want = raw[sep + 1..].trim();
    for (i, alias) in AGE_ALIASES.iter().enumerate() {
        if age_eq(want, alias) {
            return Some(i / 2 + 1);
        }
    }
    None
}

fn age_eq(raw: &str, alias: &str) -> bool {
    let mut j = 0usize;
    let ab = alias.as_bytes();
    for b in raw.bytes() {
        if b == b'_' || b == b'-' || b == b' ' {
            continue;
        }
        if j >= ab.len() || b.to_ascii_lowercase() != ab[j] {
            return false;
        }
        j += 1;
    }
    j == ab.len()
}

fn age_has(want: usize, c: u32) -> bool {
    let bytes = UCD_AGE.as_bytes();
    let mut at = 0usize;
    let mut prev = 0u64;
    while at < bytes.len() {
        let gap = var_u(bytes, &mut at);
        let span = var_u(bytes, &mut at);
        if at >= bytes.len() {
            break;
        }
        let id = (vdigit(bytes[at]) >> 1) + 1;
        at += 1;
        let lo = prev + gap;
        let hi = lo + span + 1;
        if id as usize <= want && (c as u64) >= lo && (c as u64) < hi {
            return true;
        }
        prev = hi;
    }
    false
}

pub fn property(name: &str, c: char) -> bool {
    let cp = c as u32;
    let mut owned = name.trim().to_string();
    let mut negated = false;
    if let Some(rest) = owned.strip_prefix('^') {
        negated = true;
        owned = rest.to_string();
    }
    if let Some(at) = owned.find("!=") {
        owned = format!("{}={}", &owned[..at], &owned[at + 2..]);
        negated = !negated;
    }
    let mut raw = owned.as_str();
    let is_at = is_prefix_len(raw);
    if is_at > 0 {
        raw = &raw[is_at..];
    }
    let hit = property_inner(raw, cp);
    if negated {
        !hit
    } else {
        hit
    }
}

fn property_inner(raw: &str, cp: u32) -> bool {
    if let Some(want) = age_want(raw) {
        return age_has(want, cp);
    }
    if let Some(sep) = raw.find(['=', ':']) {
        let key = normalize_prop_name(&raw[..sep]);
        if key == "scx" || key == "scriptextensions" {
            let n = normalize_prop_name(&raw[sep + 1..]);
            if let Some(t) = script_table(&n, true) {
                return table_has(t, cp);
            }
            return false;
        }
        if key == "sc" || key == "script" {
            let n = normalize_prop_name(&raw[sep + 1..]);
            if let Some(t) = script_table(&n, false) {
                return table_has(t, cp);
            }
            return false;
        }
    }
    let mask = gc_mask_long(raw);
    if mask != 0 {
        return gc_has(mask, cp);
    }
    let n = normalize_prop_name(raw);
    if let Some(t) = script_table(&n, false) {
        return table_has(t, cp);
    }
    if let Some(t) = binary_table(&n) {
        return table_has(t, cp);
    }
    match n.as_str() {
        "word" | "w" => is_word(cp),
        "space" | "whitespace" | "wspace" => table_has(UCD_SPACE, cp),
        "digit" | "d" => table_has(UCD_DIGIT, cp),
        "graph" => table_has(UCD_PCRE_GRAPH, cp),
        "print" => table_has(UCD_PCRE_PRINT, cp),
        "any" => cp <= 0x10FFFF && !(0xD800..=0xDFFF).contains(&cp),
        "ascii" => cp < 128,
        _ => false,
    }
}

pub fn is_word(cp: u32) -> bool {
    if cp < 128 {
        return (cp >= b'0' as u32 && cp <= b'9' as u32)
            || (cp >= b'A' as u32 && cp <= b'Z' as u32)
            || (cp >= b'a' as u32 && cp <= b'z' as u32)
            || cp == b'_' as u32;
    }
    table_has(UCD_WORD, cp)
}

pub fn is_digit(cp: u32) -> bool {
    table_has(UCD_DIGIT, cp)
}

pub fn is_space(cp: u32) -> bool {
    table_has(UCD_SPACE, cp)
}

pub fn simple_fold_char(c: char) -> char {
    let cp = c as u32;
    if let Some(folded) = fold_lookup(cp) {
        char::from_u32(folded).unwrap_or(c)
    } else {
        c
    }
}

fn fold_lookup(cp: u32) -> Option<u32> {
    let bytes = UCD_FOLD.as_bytes();
    let mut at = 0usize;
    let mut prev = 0u64;
    while at < bytes.len() {
        let gap = var_u(bytes, &mut at);
        let meta = var_u(bytes, &mut at);
        let delta = var_s(bytes, &mut at);
        let p0 = prev + gap;
        let count = (meta >> 1) + 1;
        let step = (meta & 1) + 1;
        for k in 0..count {
            let plain = p0 + k * step;
            if plain == cp as u64 {
                return Some((plain as i64 + delta) as u32);
            }
        }
        prev = p0;
    }
    None
}

pub fn fold_eq(a: char, b: char) -> bool {
    simple_fold_char(a) == simple_fold_char(b) || a.eq_ignore_ascii_case(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digit_table_is_nd_only() {
        assert!(is_digit(b'2' as u32));
        assert!(!is_digit(b'd' as u32));
        assert!(!is_digit(b':' as u32));
    }

    #[test]
    fn greek_and_latin_scripts_match_blood_counts() {
        assert!(property("Greek", 'α'));
        assert!(property("IsGreek", 'Ω'));
        assert!(!property("Greek", 'A'));
        assert!(property("Latin", 'A'));
        assert!(property("sc=Latn", 'é'));
        assert!(property("Han", '中'));
        assert!(property("Alphabetic", 'A'));
        assert!(property("White_Space", ' '));
        assert!(property("Emoji", '😀'));
        assert!(!property("Emoji", 'A'));
    }

    #[test]
    fn simple_fold_maps_long_s_and_kelvin() {
        assert!(fold_eq('ſ', 's'));
        assert!(fold_eq('K', 'k'));
        assert_eq!(simple_fold_char('A'), 'a');
    }
}
