//! Single-literal scan matching Blood `LitScanProbe`: rarest-byte / two-byte
//! probe, adaptive rare-byte then pair scan, and `lit_holds` verification.

use crate::freq::{byte_freq, BYTE_RANK};
use crate::simd;

#[derive(Clone, Copy, Debug)]
pub struct LitScanProbe {
    pub has_pair: bool,
    pub k1: usize,
    pub k2: usize,
    pub c1: u8,
    pub c2: u8,
}

pub fn find_pair_offsets(needle: &[u8]) -> (usize, usize) {
    debug_assert!(needle.len() >= 2);
    let n = needle.len();
    let mut k1 = 0usize;
    let mut c1 = needle[0];
    let mut r1 = BYTE_RANK[c1 as usize] as usize;
    let mut k2 = n;
    let mut r2 = 256usize;
    for i in 1..n {
        let b = needle[i];
        let r = BYTE_RANK[b as usize] as usize;
        if r < r1 {
            k2 = k1;
            r2 = r1;
            k1 = i;
            c1 = b;
            r1 = r;
        } else if b != c1 && r < r2 {
            k2 = i;
            r2 = r;
        }
    }
    if k2 == n {
        k2 = n - 1;
    }
    (k1, k2)
}

pub fn make_lit_probe(needle: &[u8]) -> LitScanProbe {
    if needle.is_empty() {
        return LitScanProbe {
            has_pair: false,
            k1: 0,
            k2: 0,
            c1: 0,
            c2: 0,
        };
    }
    if needle.len() >= 2 {
        let (k1, k2) = find_pair_offsets(needle);
        return LitScanProbe {
            has_pair: true,
            k1,
            k2,
            c1: needle[k1],
            c2: needle[k2],
        };
    }
    LitScanProbe {
        has_pair: false,
        k1: 0,
        k2: 0,
        c1: needle[0],
        c2: needle[0],
    }
}

#[inline]
pub fn lit_holds(hay: &[u8], at: usize, needle: &[u8]) -> bool {
    let m = needle.len();
    if at + m > hay.len() {
        return false;
    }
    hay[at..at + m] == *needle
}

/// First occurrence of `needle` in `data[from..]`, or `data.len()`.
pub fn find_lit(data: &[u8], from: usize, needle: &[u8], probe: LitScanProbe) -> usize {
    if needle.is_empty() {
        return from.min(data.len());
    }
    if from >= data.len() || data.len() - from < needle.len() {
        return data.len();
    }
    if needle.len() == 1 {
        return simd::find_byte(data, from, needle[0]);
    }
    if probe.has_pair {
        return find_exact_adaptive(data, from, data.len(), needle, probe);
    }
    memchr::memmem::find(&data[from..], needle)
        .map(|i| from + i)
        .unwrap_or(data.len())
}

fn find_exact_adaptive(
    data: &[u8],
    from: usize,
    to: usize,
    needle: &[u8],
    mut probe: LitScanProbe,
) -> usize {
    let m = needle.len();
    if m < 2 || from >= to || to > data.len() || to - from < m {
        return to;
    }
    let starts = to - from - m + 1;
    if starts >= 256 && byte_freq(probe.c1) <= 64 {
        let a_from = from + probe.k1;
        if a_from + starts <= data.len() {
            let a = &data[a_from..a_from + starts];
            let mut at = 0usize;
            let mut false_pos = 0u64;
            while at < starts {
                let hit = simd::next_byte_hit(a, at, probe.c1);
                if hit >= starts {
                    return to;
                }
                if lit_holds(data, from + hit, needle) {
                    return from + hit;
                }
                false_pos += 1;
                at = hit + 1;
                if at < (false_pos as usize).saturating_mul(2048) {
                    return find_exact_pair(data, from + at, to, needle, &mut probe);
                }
            }
            return to;
        }
    }
    find_exact_pair(data, from, to, needle, &mut probe)
}

fn find_exact_pair(
    data: &[u8],
    from: usize,
    to: usize,
    needle: &[u8],
    probe: &mut LitScanProbe,
) -> usize {
    let m = needle.len();
    if m < 2 || from >= to || to > data.len() || to - from < m {
        return to;
    }
    let starts = to - from - m + 1;
    let mut k1 = probe.k1;
    let mut k2 = probe.k2;
    let mut c1 = probe.c1;
    let mut c2 = probe.c2;
    let mut at = 0usize;
    let mut fp = 0u64;
    let mut reprobes = 0u8;
    while at < starts {
        if from + k1 + starts > data.len() || from + k2 + starts > data.len() {
            break;
        }
        let a = &data[from + k1..from + k1 + starts];
        let b = &data[from + k2..from + k2 + starts];
        let hit = simd::next_pair_hit(a, b, at, c1, c2);
        if hit >= starts {
            return to;
        }
        if lit_holds(data, from + hit, needle) {
            probe.k1 = k1;
            probe.k2 = k2;
            probe.c1 = c1;
            probe.c2 = c2;
            return from + hit;
        }
        fp += 1;
        if m >= 3 && ((reprobes == 0 && fp >= 16) || (reprobes == 1 && fp >= 64)) {
            let cand = from + hit;
            for mm in (0..m).rev() {
                if mm != k1 && mm != k2 && data[cand + mm] != needle[mm] {
                    if reprobes == 0 {
                        k2 = mm;
                        c2 = needle[mm];
                    } else {
                        k1 = mm;
                        c1 = needle[mm];
                    }
                    break;
                }
            }
            reprobes += 1;
        }
        at = hit + 1;
    }
    // Scalar tail / column rebuild fallback.
    let mut pos = from + at;
    while pos + m <= to {
        if lit_holds(data, pos, needle) {
            return pos;
        }
        pos += 1;
    }
    to
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_probe_finds_literal() {
        let needle = b"Sherlock";
        let probe = make_lit_probe(needle);
        assert!(probe.has_pair);
        let hay = b"xx Sherlock Holmes and Sherlock again";
        let at = find_lit(hay, 0, needle, probe);
        assert_eq!(at, 3);
        let at2 = find_lit(hay, at + 1, needle, probe);
        assert_eq!(&hay[at2..at2 + needle.len()], needle);
    }

    #[test]
    fn pair_offsets_prefer_rare_distinct_bytes() {
        let (k1, k2) = find_pair_offsets(b"aaaa");
        assert_eq!((k1, k2), (0, 3));
        let (p1, p2) = find_pair_offsets(b"aa");
        assert_eq!((p1, p2), (0, 1));
    }
}
