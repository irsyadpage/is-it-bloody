//! `-E` / `--encoding` transcoding for the encodings Blood lists.

use crate::cli::Encoding;

pub fn decode(data: &[u8], encoding: Encoding) -> Vec<u8> {
    match encoding {
        Encoding::None => data.to_vec(),
        Encoding::Auto => decode_auto(data),
        Encoding::Utf8 => strip_utf8_bom(data).to_vec(),
        Encoding::Utf16 => decode_utf16_auto(data),
        Encoding::Utf16Le => decode_utf16_endian(data, false),
        Encoding::Utf16Be => decode_utf16_endian(data, true),
        Encoding::Latin1 => latin1_to_utf8(data),
        Encoding::Windows1252 => cp1252_to_utf8(data),
    }
}

pub fn decode_bom(data: &[u8]) -> Option<Vec<u8>> {
    if data.starts_with(&[0xEF, 0xBB, 0xBF])
        || data.starts_with(&[0xFF, 0xFE])
        || data.starts_with(&[0xFE, 0xFF])
    {
        Some(decode_auto(data))
    } else {
        None
    }
}

pub fn has_bom(data: &[u8]) -> bool {
    data.starts_with(&[0xEF, 0xBB, 0xBF])
        || data.starts_with(&[0xFF, 0xFE])
        || data.starts_with(&[0xFE, 0xFF])
}

fn decode_auto(data: &[u8]) -> Vec<u8> {
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return data[3..].to_vec();
    }
    if data.starts_with(&[0xFF, 0xFE]) {
        return utf16_to_utf8(&data[2..], false);
    }
    if data.starts_with(&[0xFE, 0xFF]) {
        return utf16_to_utf8(&data[2..], true);
    }
    data.to_vec()
}

fn strip_utf8_bom(data: &[u8]) -> &[u8] {
    data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data)
}

fn decode_utf16_endian(data: &[u8], be: bool) -> Vec<u8> {
    if data.starts_with(&[0xFE, 0xFF]) {
        return utf16_to_utf8(&data[2..], true);
    }
    if data.starts_with(&[0xFF, 0xFE]) {
        return utf16_to_utf8(&data[2..], false);
    }
    utf16_to_utf8(data, be)
}

fn decode_utf16_auto(data: &[u8]) -> Vec<u8> {
    if data.starts_with(&[0xFE, 0xFF]) {
        utf16_to_utf8(&data[2..], true)
    } else if data.starts_with(&[0xFF, 0xFE]) {
        utf16_to_utf8(&data[2..], false)
    } else {
        utf16_to_utf8(data, false)
    }
}

fn utf16_to_utf8(data: &[u8], be: bool) -> Vec<u8> {
    let mut units = Vec::with_capacity(data.len() / 2);
    let mut i = 0;
    while i + 1 < data.len() {
        let u = if be {
            u16::from_be_bytes([data[i], data[i + 1]])
        } else {
            u16::from_le_bytes([data[i], data[i + 1]])
        };
        units.push(u);
        i += 2;
    }
    String::from_utf16_lossy(&units).into_bytes()
}

fn latin1_to_utf8(data: &[u8]) -> Vec<u8> {
    let mut out = String::with_capacity(data.len());
    for &b in data {
        out.push(b as char);
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Encoding;

    #[test]
    fn utf16le_decodes_ascii() {
        let raw = b"A\x00B\x00\n\x00";
        assert_eq!(decode(raw, Encoding::Utf16Le), b"AB\n");
    }
}

fn cp1252_to_utf8(data: &[u8]) -> Vec<u8> {
    const MAP: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}',
        '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    let mut out = String::with_capacity(data.len());
    for &b in data {
        if (0x80..=0x9F).contains(&b) {
            out.push(MAP[(b - 0x80) as usize]);
        } else {
            out.push(b as char);
        }
    }
    out.into_bytes()
}
