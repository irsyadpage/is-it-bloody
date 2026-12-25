//! Teddy nibble/shuffle multi-literal scan for 4..=64 needles.
//!
//! Blood uses SlimTeddy for 2..=8 literals and FatTeddy for 9..=64. This
//! port keeps the fused SmallPair scan for 2..=3 arms and uses Teddy for
//! 4..=64, with AVX2 `vpshufb` kernels when available and a scalar nibble
//! lookup otherwise. Aho-Corasick remains the fallback when Teddy cannot
//! be built.

use crate::freq::byte_freq;
use crate::simd;

const TEDDY_MIN: usize = 4;
const TEDDY_MAX: usize = 64;

#[derive(Clone)]
pub struct Teddy {
    needles: Vec<Vec<u8>>,
    min_len: usize,
    fat: bool,
    c0: usize,
    c1: usize,
    c2: usize,
    two_byte: bool,
    has_c2: bool,
    lo0a: [u8; 32],
    hi0a: [u8; 32],
    lo1a: [u8; 32],
    hi1a: [u8; 32],
    lo2a: [u8; 32],
    hi2a: [u8; 32],
    lo0b: [u8; 32],
    hi0b: [u8; 32],
    lo1b: [u8; 32],
    hi1b: [u8; 32],
    lo2b: [u8; 32],
    hi2b: [u8; 32],
    first_mask: [u8; 256],
    fold: bool,
}

impl Teddy {
    pub fn build(needles: &[Vec<u8>]) -> Option<Self> {
        Self::build_fold(needles, false)
    }

    pub fn build_fold(needles: &[Vec<u8>], fold: bool) -> Option<Self> {
        let mut live: Vec<Vec<u8>> = needles.iter().filter(|n| !n.is_empty()).cloned().collect();
        if fold {
            for n in &mut live {
                for b in n.iter_mut() {
                    *b = b.to_ascii_lowercase();
                }
            }
        }
        if live.len() < TEDDY_MIN || live.len() > TEDDY_MAX {
            return None;
        }
        let min_len = live.iter().map(|n| n.len()).min().unwrap_or(0);
        if min_len == 0 {
            return None;
        }
        let fat = live.len() >= 9;
        let mut t = if fat {
            build_fat(&live, min_len, fold)
        } else {
            build_slim(&live, min_len, fold)
        };
        t.needles = live;
        t.min_len = min_len;
        t.fat = fat;
        t.fold = fold;
        for n in &t.needles {
            t.first_mask[n[0] as usize] = 1;
            if fold {
                let twin = ascii_twin(n[0]);
                t.first_mask[twin as usize] = 1;
            }
        }
        Some(t)
    }

    pub fn find_at(&self, data: &[u8], from: usize) -> Option<(usize, usize)> {
        if from >= data.len() || self.min_len == 0 || from + self.min_len > data.len() {
            return None;
        }
        if simd::avx2() {
            #[cfg(target_arch = "x86_64")]
            unsafe {
                if let Some(hit) = self.find_avx2(data, from) {
                    return Some(hit);
                }
                return None;
            }
        }
        self.find_scalar(data, from)
    }

    fn find_scalar(&self, data: &[u8], from: usize) -> Option<(usize, usize)> {
        let last = data.len() - self.min_len;
        let mut p = from;
        while p <= last {
            if self.first_mask[data[p] as usize] != 0 && self.candidate(data, p) {
                if let Some(hit) = self.verify(data, p) {
                    return Some(hit);
                }
            }
            p += 1;
        }
        None
    }

    fn candidate(&self, data: &[u8], at: usize) -> bool {
        if !self.two_byte {
            return nibble_hit(&self.lo0a, &self.hi0a, data[at + self.c0])
                || (self.fat && nibble_hit(&self.lo0b, &self.hi0b, data[at + self.c0]));
        }
        if at + self.c0.max(self.c1) >= data.len() {
            return false;
        }
        let a = data[at + self.c0];
        let b = data[at + self.c1];
        let mut ok = nibble_hit(&self.lo0a, &self.hi0a, a) && nibble_hit(&self.lo1a, &self.hi1a, b);
        if self.fat {
            ok |= nibble_hit(&self.lo0b, &self.hi0b, a) && nibble_hit(&self.lo1b, &self.hi1b, b);
        }
        if ok && self.has_c2 && at + self.c2 < data.len() {
            let c = data[at + self.c2];
            let mut c_ok = nibble_hit(&self.lo2a, &self.hi2a, c);
            if self.fat {
                c_ok |= nibble_hit(&self.lo2b, &self.hi2b, c);
            }
            ok = c_ok && {
                let mut bank_a =
                    nibble_hit(&self.lo0a, &self.hi0a, a) && nibble_hit(&self.lo1a, &self.hi1a, b);
                let mut bank_b = self.fat
                    && nibble_hit(&self.lo0b, &self.hi0b, a)
                    && nibble_hit(&self.lo1b, &self.hi1b, b);
                if bank_a {
                    bank_a = nibble_hit(&self.lo2a, &self.hi2a, c);
                }
                if bank_b {
                    bank_b = nibble_hit(&self.lo2b, &self.hi2b, c);
                }
                bank_a || bank_b
            };
        }
        ok
    }

    fn verify(&self, data: &[u8], at: usize) -> Option<(usize, usize)> {
        for needle in &self.needles {
            if at + needle.len() <= data.len() && needle_eq(&data[at..at + needle.len()], needle, self.fold)
            {
                return Some((at, at + needle.len()));
            }
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn find_avx2(&self, data: &[u8], from: usize) -> Option<(usize, usize)> {
        use std::arch::x86_64::*;
        if !self.two_byte {
            return self.find_avx2_one(data, from);
        }
        let starts = data.len() - from - self.min_len + 1;
        if from + self.c0 + starts > data.len() || from + self.c1 + starts > data.len() {
            return self.find_scalar(data, from);
        }
        let a = data.as_ptr().add(from + self.c0);
        let b = data.as_ptr().add(from + self.c1);
        let lo0a = load_table(&self.lo0a);
        let hi0a = load_table(&self.hi0a);
        let lo1a = load_table(&self.lo1a);
        let hi1a = load_table(&self.hi1a);
        let lo0b = load_table(&self.lo0b);
        let hi0b = load_table(&self.hi0b);
        let lo1b = load_table(&self.lo1b);
        let hi1b = load_table(&self.hi1b);
        let m0f = _mm256_set1_epi8(0x0f);
        let zero = _mm256_setzero_si256();
        let mut at = 0usize;
        while at + 32 <= starts {
            let v0 = _mm256_loadu_si256(a.add(at) as *const __m256i);
            let v1 = _mm256_loadu_si256(b.add(at) as *const __m256i);
            let mut ma = nibble_mask(v0, lo0a, hi0a, m0f);
            ma = _mm256_and_si256(ma, nibble_mask(v1, lo1a, hi1a, m0f));
            let mut hit = ma;
            if self.fat {
                let mut mb = nibble_mask(v0, lo0b, hi0b, m0f);
                mb = _mm256_and_si256(mb, nibble_mask(v1, lo1b, hi1b, m0f));
                hit = _mm256_or_si256(ma, mb);
                if self.has_c2 && from + at + self.c2 + 32 <= data.len() {
                    let v2 = _mm256_loadu_si256(data.as_ptr().add(from + at + self.c2) as *const __m256i);
                    ma = _mm256_and_si256(ma, nibble_mask(v2, load_table(&self.lo2a), load_table(&self.hi2a), m0f));
                    mb = _mm256_and_si256(mb, nibble_mask(v2, load_table(&self.lo2b), load_table(&self.hi2b), m0f));
                    hit = _mm256_or_si256(ma, mb);
                }
            } else if self.has_c2 && from + at + self.c2 + 32 <= data.len() {
                let v2 = _mm256_loadu_si256(data.as_ptr().add(from + at + self.c2) as *const __m256i);
                hit = _mm256_and_si256(hit, nibble_mask(v2, load_table(&self.lo2a), load_table(&self.hi2a), m0f));
            }
            let eq = _mm256_cmpeq_epi8(hit, zero);
            let mask = !_mm256_movemask_epi8(eq) as u32;
            if mask != 0 {
                let mut bits = mask;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    let pos = from + at + bit;
                    if let Some(found) = self.verify(data, pos) {
                        return Some(found);
                    }
                    bits &= bits - 1;
                }
            }
            at += 32;
        }
        if at < starts {
            return self.find_scalar(data, from + at);
        }
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn find_avx2_one(&self, data: &[u8], from: usize) -> Option<(usize, usize)> {
        use std::arch::x86_64::*;
        let lo0a = load_table(&self.lo0a);
        let hi0a = load_table(&self.hi0a);
        let lo0b = load_table(&self.lo0b);
        let hi0b = load_table(&self.hi0b);
        let m0f = _mm256_set1_epi8(0x0f);
        let zero = _mm256_setzero_si256();
        let mut at = from;
        while at + 32 <= data.len() {
            let v = _mm256_loadu_si256(data.as_ptr().add(at) as *const __m256i);
            let mut hit = nibble_mask(v, lo0a, hi0a, m0f);
            if self.fat {
                hit = _mm256_or_si256(hit, nibble_mask(v, lo0b, hi0b, m0f));
            }
            let eq = _mm256_cmpeq_epi8(hit, zero);
            let mask = !_mm256_movemask_epi8(eq) as u32;
            if mask != 0 {
                let mut bits = mask;
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    let pos = at + bit;
                    if pos + self.min_len <= data.len() {
                        if let Some(found) = self.verify(data, pos) {
                            return Some(found);
                        }
                    }
                    bits &= bits - 1;
                }
            }
            at += 32;
        }
        self.find_scalar(data, at)
    }
}

fn nibble_hit(lo: &[u8; 32], hi: &[u8; 32], b: u8) -> bool {
    lo[(b & 0x0f) as usize] & hi[(b >> 4) as usize] != 0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn load_table(t: &[u8; 32]) -> std::arch::x86_64::__m256i {
    std::arch::x86_64::_mm256_loadu_si256(t.as_ptr() as *const std::arch::x86_64::__m256i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn nibble_mask(
    v: std::arch::x86_64::__m256i,
    lo: std::arch::x86_64::__m256i,
    hi: std::arch::x86_64::__m256i,
    m0f: std::arch::x86_64::__m256i,
) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    let low = _mm256_and_si256(v, m0f);
    let high = _mm256_and_si256(_mm256_srli_epi16(v, 4), m0f);
    _mm256_and_si256(_mm256_shuffle_epi8(lo, low), _mm256_shuffle_epi8(hi, high))
}

fn empty_teddy() -> Teddy {
    Teddy {
        needles: Vec::new(),
        min_len: 0,
        fat: false,
        c0: 0,
        c1: 1,
        c2: 0,
        two_byte: false,
        has_c2: false,
        lo0a: [0; 32],
        hi0a: [0; 32],
        lo1a: [0; 32],
        hi1a: [0; 32],
        lo2a: [0; 32],
        hi2a: [0; 32],
        lo0b: [0; 32],
        hi0b: [0; 32],
        lo1b: [0; 32],
        hi1b: [0; 32],
        lo2b: [0; 32],
        hi2b: [0; 32],
        first_mask: [0; 256],
        fold: false,
    }
}

fn ascii_twin(b: u8) -> u8 {
    if b.is_ascii_lowercase() {
        b.to_ascii_uppercase()
    } else if b.is_ascii_uppercase() {
        b.to_ascii_lowercase()
    } else {
        b
    }
}

fn needle_eq(hay: &[u8], needle: &[u8], fold: bool) -> bool {
    if hay.len() != needle.len() {
        return false;
    }
    if !fold {
        return hay == needle;
    }
    hay.iter()
        .zip(needle.iter())
        .all(|(&h, &n)| h == n || h.to_ascii_lowercase() == n)
}

fn add_byte_fold(lo: &mut [u8; 32], hi: &mut [u8; 32], b: u8, bit: u8, fold: bool) {
    let raw = if fold { b.to_ascii_lowercase() } else { b };
    let l = (raw & 0x0f) as usize;
    let h = (raw >> 4) as usize;
    lo[l] |= bit;
    lo[l + 16] |= bit;
    hi[h] |= bit;
    hi[h + 16] |= bit;
    if fold {
        let twin = ascii_twin(raw);
        if twin != raw {
            let l = (twin & 0x0f) as usize;
            let h = (twin >> 4) as usize;
            lo[l] |= bit;
            lo[l + 16] |= bit;
            hi[h] |= bit;
            hi[h + 16] |= bit;
        }
    }
}

fn col_weights(lo: &[u8; 32], hi: &[u8; 32]) -> [u64; 8] {
    let mut w = [0u64; 8];
    for hn in 0..16 {
        let hm = hi[hn];
        if hm == 0 {
            continue;
        }
        let base = hn << 4;
        for ln in 0..16 {
            let mut m = lo[ln] & hm;
            if m == 0 {
                continue;
            }
            let f = byte_freq((base | ln) as u8);
            while m != 0 {
                let b = m.trailing_zeros() as usize;
                w[b] = w[b].saturating_add(f);
                m &= m - 1;
            }
        }
    }
    w
}

fn fat_bucket(needle: &[u8], idx: usize, count: usize, c0: usize, c1: usize) -> usize {
    if count <= 16 {
        return idx & 15;
    }
    let x0 = needle[c0] as usize;
    let x1 = needle[c1] as usize;
    ((x0 * 31) ^ (x1 * 17) ^ (x0 >> 3)) & 15
}

fn fat_add_fold(t: &mut Teddy, col: usize, bank_a: bool, b: u8, bit: u8, fold: bool) {
    match (col, bank_a) {
        (0, true) => add_byte_fold(&mut t.lo0a, &mut t.hi0a, b, bit, fold),
        (0, false) => add_byte_fold(&mut t.lo0b, &mut t.hi0b, b, bit, fold),
        (1, true) => add_byte_fold(&mut t.lo1a, &mut t.hi1a, b, bit, fold),
        (1, false) => add_byte_fold(&mut t.lo1b, &mut t.hi1b, b, bit, fold),
        (2, true) => add_byte_fold(&mut t.lo2a, &mut t.hi2a, b, bit, fold),
        _ => add_byte_fold(&mut t.lo2b, &mut t.hi2b, b, bit, fold),
    }
}

fn build_slim(needles: &[Vec<u8>], min_len: usize, fold: bool) -> Teddy {
    let mut t = empty_teddy();
    if min_len == 1 {
        for (i, n) in needles.iter().enumerate() {
            add_byte_fold(&mut t.lo0a, &mut t.hi0a, n[0], 1 << (i & 7), fold);
        }
        t.two_byte = false;
        t.c0 = 0;
        return t;
    }
    let cap = min_len.min(8);
    let mut best_score = u64::MAX;
    let mut best_c0 = 0usize;
    let mut best_c1 = 1usize;
    let mut best = empty_teddy();
    let mut best_w0 = [0u64; 8];
    let mut best_w1 = [0u64; 8];
    for c0 in 0..cap {
        for c1 in (c0 + 1)..cap {
            let mut lo0 = [0u8; 32];
            let mut hi0 = [0u8; 32];
            let mut lo1 = [0u8; 32];
            let mut hi1 = [0u8; 32];
            for (i, n) in needles.iter().enumerate() {
                let bit = 1u8 << (i & 7);
                add_byte_fold(&mut lo0, &mut hi0, n[c0], bit, fold);
                add_byte_fold(&mut lo1, &mut hi1, n[c1], bit, fold);
            }
            let w0 = col_weights(&lo0, &hi0);
            let w1 = col_weights(&lo1, &hi1);
            let mut score = 0u64;
            for b in 0..8 {
                score = score.saturating_add(w0[b].saturating_mul(w1[b]));
            }
            if score < best_score {
                best_score = score;
                best_c0 = c0;
                best_c1 = c1;
                best.lo0a = lo0;
                best.hi0a = hi0;
                best.lo1a = lo1;
                best.hi1a = hi1;
                best_w0 = w0;
                best_w1 = w1;
            }
        }
    }
    t = best;
    t.two_byte = true;
    t.c0 = best_c0;
    t.c1 = best_c1;
    if cap >= 3 && best_score > 250_000 {
        let mut best_s3 = u64::MAX;
        for c2 in 0..cap {
            if c2 == best_c0 || c2 == best_c1 {
                continue;
            }
            let mut lo2 = [0u8; 32];
            let mut hi2 = [0u8; 32];
            for (i, n) in needles.iter().enumerate() {
                add_byte_fold(&mut lo2, &mut hi2, n[c2], 1 << (i & 7), fold);
            }
            let w2 = col_weights(&lo2, &hi2);
            let mut s3 = 0u64;
            for b in 0..8 {
                s3 = s3.saturating_add(((best_w0[b].saturating_mul(best_w1[b]) / 64) + 1).saturating_mul(w2[b]));
            }
            if s3 < best_s3 {
                best_s3 = s3;
                t.has_c2 = true;
                t.c2 = c2;
                t.lo2a = lo2;
                t.hi2a = hi2;
            }
        }
    }
    t
}

fn build_fat(needles: &[Vec<u8>], min_len: usize, fold: bool) -> Teddy {
    let mut t = empty_teddy();
    t.fat = true;
    let count = needles.len();
    if min_len == 1 {
        for (i, n) in needles.iter().enumerate() {
            let bk = i & 15;
            if bk < 8 {
                add_byte_fold(&mut t.lo0a, &mut t.hi0a, n[0], 1 << bk, fold);
            } else {
                add_byte_fold(&mut t.lo0b, &mut t.hi0b, n[0], 1 << (bk - 8), fold);
            }
        }
        t.two_byte = false;
        return t;
    }
    let cap = min_len.min(8);
    let mut best_score = u64::MAX;
    let mut bc0 = 0usize;
    let mut bc1 = 1usize;
    let mut best = empty_teddy();
    for c0 in 0..cap {
        for c1 in (c0 + 1)..cap {
            let mut cand = empty_teddy();
            for (i, n) in needles.iter().enumerate() {
                let bk = fat_bucket(n, i, count, c0, c1);
                let (bank_a, bit) = if bk < 8 {
                    (true, 1u8 << bk)
                } else {
                    (false, 1u8 << (bk - 8))
                };
                fat_add_fold(&mut cand, 0, bank_a, n[c0], bit, fold);
                fat_add_fold(&mut cand, 1, bank_a, n[c1], bit, fold);
            }
            let w0a = col_weights(&cand.lo0a, &cand.hi0a);
            let w0b = col_weights(&cand.lo0b, &cand.hi0b);
            let w1a = col_weights(&cand.lo1a, &cand.hi1a);
            let w1b = col_weights(&cand.lo1b, &cand.hi1b);
            let mut sc = 0u64;
            for b in 0..8 {
                sc = sc
                    .saturating_add(w0a[b].saturating_mul(w1a[b]))
                    .saturating_add(w0b[b].saturating_mul(w1b[b]));
            }
            if sc < best_score {
                best_score = sc;
                bc0 = c0;
                bc1 = c1;
                best = cand;
            }
        }
    }
    t = best;
    t.fat = true;
    t.two_byte = true;
    t.c0 = bc0;
    t.c1 = bc1;
    if cap >= 3 {
        let mut best_s3 = u64::MAX;
        for c2 in 0..cap {
            if c2 == bc0 || c2 == bc1 {
                continue;
            }
            let mut lo2a = [0u8; 32];
            let mut hi2a = [0u8; 32];
            let mut lo2b = [0u8; 32];
            let mut hi2b = [0u8; 32];
            for (i, n) in needles.iter().enumerate() {
                let bk = fat_bucket(n, i, count, bc0, bc1);
                if bk < 8 {
                    add_byte_fold(&mut lo2a, &mut hi2a, n[c2], 1 << bk, fold);
                } else {
                    add_byte_fold(&mut lo2b, &mut hi2b, n[c2], 1 << (bk - 8), fold);
                }
            }
            let w2a = col_weights(&lo2a, &hi2a);
            let w2b = col_weights(&lo2b, &hi2b);
            let mut s3 = 0u64;
            for b in 0..8 {
                s3 = s3.saturating_add(w2a[b]).saturating_add(w2b[b]);
            }
            if s3 < best_s3 {
                best_s3 = s3;
                t.has_c2 = true;
                t.c2 = c2;
                t.lo2a = lo2a;
                t.hi2a = hi2a;
                t.lo2b = lo2b;
                t.hi2b = hi2b;
            }
        }
    }
    t
}

/// Blood `extract_teddy`: walk a pattern and collect a sound 2..=64 literal set.
pub fn extract_teddy_literals(pattern: &str) -> Vec<Vec<u8>> {
    extract_teddy_literals_fold(pattern, false)
}

pub fn extract_teddy_literals_fold(pattern: &str, fold: bool) -> Vec<Vec<u8>> {
    let mut lits = vec![Vec::new()];
    if !teddy_walk(pattern.as_bytes(), 0, pattern.len(), &mut lits) {
        return Vec::new();
    }
    lits.retain(|l| !l.is_empty());
    if fold {
        let Some(expanded) = expand_fold_twins(&lits) else {
            return Vec::new();
        };
        lits = expanded;
    }
    if lits.len() < 2 || lits.len() > 64 {
        return Vec::new();
    }
    lits.sort();
    lits.dedup();
    if lits.len() < 2 {
        Vec::new()
    } else {
        lits
    }
}

/// Expand `s`/`S` to `ſ` and `k`/`K` to `K` the way Blood `build_sk_teddy` does.
pub fn expand_fold_twins(needles: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let mut total = 0usize;
    for n in needles {
        if n.is_empty() {
            return None;
        }
        let sk = n.iter().filter(|&&b| matches!(b | 32, b's' | b'k')).count();
        if sk > 6 {
            return None;
        }
        total = total.saturating_add(1usize << sk);
        if total > 64 {
            return None;
        }
    }
    let mut expanded = Vec::with_capacity(total);
    for n in needles {
        let positions: Vec<usize> = n
            .iter()
            .enumerate()
            .filter(|(_, b)| matches!(**b | 32, b's' | b'k'))
            .map(|(i, _)| i)
            .collect();
        let masks = 1usize << positions.len();
        for mask in 0..masks {
            let mut out = Vec::with_capacity(n.len() + positions.len() * 2);
            let mut bit = 0usize;
            for (i, &b) in n.iter().enumerate() {
                if positions.get(bit) == Some(&i) {
                    if (mask & (1 << bit)) != 0 {
                        if (b | 32) == b's' {
                            out.extend_from_slice("ſ".as_bytes());
                        } else {
                            out.extend_from_slice("K".as_bytes());
                        }
                    } else {
                        out.push(b.to_ascii_lowercase());
                    }
                    bit += 1;
                } else {
                    out.push(b);
                }
            }
            expanded.push(out);
        }
    }
    Some(expanded)
}

fn teddy_walk(bytes: &[u8], mut i: usize, end: usize, lits: &mut Vec<Vec<u8>>) -> bool {
    while i < end {
        let b = bytes[i];
        if b == b'|' {
            return false;
        }
        if b == b'(' {
            if let Some((alts, next)) = split_alts(bytes, i) {
                let mut next_lits = Vec::new();
                for (lo, hi) in alts {
                    for prefix in lits.iter() {
                        let mut sub = vec![prefix.clone()];
                        if !teddy_walk(bytes, lo, hi, &mut sub) {
                            return false;
                        }
                        next_lits.extend(sub);
                        if next_lits.len() > 64 {
                            return false;
                        }
                    }
                }
                *lits = next_lits;
                i = next;
                continue;
            }
            return false;
        }
        if b == b'[' {
            let Some((choices, next)) = class_choices(bytes, i) else {
                return false;
            };
            if choices.len() < 2 || choices.len() > 6 {
                return false;
            }
            let mut next_lits = Vec::new();
            for prefix in lits.iter() {
                for &ch in &choices {
                    let mut t = prefix.clone();
                    t.push(ch);
                    next_lits.push(t);
                }
            }
            if next_lits.len() > 64 {
                return false;
            }
            *lits = next_lits;
            i = next;
            continue;
        }
        if matches!(b, b'*' | b'+' | b'?' | b'{' | b'^' | b'$' | b'.') {
            return !lits.iter().all(|l| l.is_empty());
        }
        if b == b'\\' {
            if i + 1 >= end {
                return false;
            }
            let n = bytes[i + 1];
            let lit = match n {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'\\' | b'.' | b'+' | b'*' | b'?' | b'(' | b')' | b'|' | b'[' | b']' | b'{'
                | b'}' | b'^' | b'$' => n,
                _ => return !lits.iter().all(|l| l.is_empty()),
            };
            for litv in lits.iter_mut() {
                litv.push(lit);
            }
            i += 2;
            continue;
        }
        if b >= 0x80 {
            return false;
        }
        for litv in lits.iter_mut() {
            litv.push(b);
            if litv.len() > 32 {
                return false;
            }
        }
        i += 1;
        if i < end && matches!(bytes[i], b'*' | b'?' | b'{') {
            return true;
        }
        if i < end && bytes[i] == b'+' {
            i += 1;
        }
    }
    true
}

fn split_alts(bytes: &[u8], open: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let mut i = open + 1;
    if bytes.get(i) == Some(&b'?') {
        if bytes.get(i + 1) == Some(&b':') {
            i += 2;
        } else {
            return None;
        }
    }
    let start = i;
    let mut depth = 1i32;
    let mut alts = Vec::new();
    let mut arm = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    alts.push((arm, i));
                    return Some((alts, i + 1));
                }
                i += 1;
            }
            b'|' if depth == 1 => {
                alts.push((arm, i));
                i += 1;
                arm = i;
            }
            b'[' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn class_choices(bytes: &[u8], open: usize) -> Option<(Vec<u8>, usize)> {
    if bytes.get(open) != Some(&b'[') {
        return None;
    }
    let mut i = open + 1;
    if bytes.get(i) == Some(&b'^') {
        return None;
    }
    let mut out = Vec::new();
    while i < bytes.len() && bytes[i] != b']' {
        if bytes[i] == b'\\' || bytes[i] == b'[' {
            return None;
        }
        if i + 1 < bytes.len()
            && matches!(bytes[i], b'&' | b'-' | b'~')
            && bytes[i + 1] == bytes[i]
        {
            return None;
        }
        if i + 2 < bytes.len() && bytes[i + 1] == b'-' && bytes[i + 2] != b']' {
            let a = bytes[i];
            let b = bytes[i + 2];
            if a > b || b - a > 5 {
                return None;
            }
            for c in a..=b {
                out.push(c);
            }
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
        if out.len() > 6 {
            return None;
        }
    }
    if bytes.get(i) == Some(&b']') && out.len() >= 2 {
        Some((out, i + 1))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::Teddy;
    use aho_corasick::AhoCorasick;

    fn collect_teddy(t: &Teddy, data: &[u8]) -> Vec<usize> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while let Some((s, _)) = t.find_at(data, pos) {
            out.push(s);
            pos = s + 1;
        }
        out
    }

    fn collect_ac(needles: &[Vec<u8>], data: &[u8]) -> Vec<usize> {
        let ac = AhoCorasick::new(needles.iter()).unwrap();
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= data.len() {
            match ac.find(&data[pos..]) {
                Some(m) => {
                    out.push(pos + m.start());
                    pos += m.start() + 1;
                }
                None => break,
            }
        }
        out
    }

    #[test]
    fn teddy_and_ac_find_same_positions_on_sample() {
        let needles: Vec<Vec<u8>> = (0..16).map(|n| format!("svc-{n:02}").into_bytes()).collect();
        let t = Teddy::build(&needles).expect("fat teddy");
        let data = b"xx svc-00 yy svc-15 zz svc-07 svc-99 svc-01 tail svc-08";
        assert_eq!(collect_teddy(&t, data), collect_ac(&needles, data));
    }

    #[test]
    fn teddy_extract_reads_literal_alternation() {
        let lits = super::extract_teddy_literals("(foo|bar|baz)");
        let got: Vec<String> = lits
            .into_iter()
            .map(|v| String::from_utf8(v).unwrap())
            .collect();
        assert_eq!(got, vec!["bar", "baz", "foo"]);
    }

    #[test]
    fn teddy_fold_twins_find_long_s() {
        let lits = super::extract_teddy_literals_fold("(status|street|stone|stand)", true);
        assert!(lits.iter().any(|n| n.windows(2).any(|w| w == "ſ".as_bytes())));
        let t = Teddy::build_fold(&lits, true).expect("fold teddy");
        let data = "xx ſtatus yy".as_bytes();
        assert!(t.find_at(data, 0).is_some());
        assert!(t.find_at(b"xx STATUS yy", 0).is_some());
    }

    #[test]
    fn slim_teddy_matches_ac() {
        let needles: Vec<Vec<u8>> = [b"alpha".as_slice(), b"bravo", b"charlie", b"delta"]
            .into_iter()
            .map(|s| s.to_vec())
            .collect();
        let t = Teddy::build(&needles).expect("slim teddy");
        let data = b"zz alpha xx charlie yy delta bravo";
        assert_eq!(collect_teddy(&t, data), collect_ac(&needles, data));
    }
}
