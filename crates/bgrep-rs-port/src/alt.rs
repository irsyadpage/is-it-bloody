//! Multi-literal `AltPlan`: Blood plan choice (2..=3 `SmallPair`, 4-arm
//! `SmallQuad`, Teddy-style nibble filter, Aho-Corasick above 64 arms).

use aho_corasick::AhoCorasick;

use crate::freq::byte_freq;
use crate::teddy::Teddy;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct SmallPair {
    pub c0: usize,
    pub c1: usize,
    pub a0: u8,
    pub b0: u8,
    pub a1: u8,
    pub b1: u8,
    pub a2: u8,
    pub b2: u8,
    pub two: bool,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct SmallQuad {
    pub c0: usize,
    pub c1: usize,
    pub a: [u8; 4],
    pub b: [u8; 4],
}

#[derive(Clone)]
pub struct AltPlan {
    pub needles: Vec<Vec<u8>>,
    pub min_len: usize,
    pub each: bool,
    pub small_pair: Option<SmallPair>,
    #[allow(dead_code)]
    pub small_quad: Option<SmallQuad>,
    ac: Option<AhoCorasick>,
    teddy: Option<Teddy>,
    fold: bool,
}

impl AltPlan {
    pub fn build(needles: Vec<Vec<u8>>) -> Self {
        Self::build_fold(needles, false)
    }

    pub fn build_fold(mut needles: Vec<Vec<u8>>, fold: bool) -> Self {
        if fold {
            if let Some(expanded) = crate::teddy::expand_fold_twins(&needles) {
                needles = expanded;
            }
        }
        let mut min_len = usize::MAX;
        let mut non_empty = 0usize;
        for n in &needles {
            if n.is_empty() {
                continue;
            }
            non_empty += 1;
            min_len = min_len.min(n.len());
        }
        if min_len == usize::MAX {
            min_len = 0;
        }
        let small_pair = if !fold && non_empty >= 2 && non_empty <= 3 && min_len >= 2 {
            best_small_pair(&needles, min_len, non_empty)
        } else {
            None
        };
        let small_quad = if non_empty == 4 && min_len >= 2 {
            best_small_quad(&needles, min_len)
        } else {
            None
        };
        let each = non_empty <= 3 && small_pair.is_none();
        let ac = if !fold && non_empty >= 2 {
            AhoCorasick::new(needles.iter().filter(|n| !n.is_empty())).ok()
        } else {
            None
        };
        let teddy = if small_pair.is_none() && non_empty >= 4 && non_empty <= 64 && min_len >= 1 {
            Teddy::build_fold(&needles, fold)
        } else {
            None
        };
        Self {
            needles,
            min_len,
            each,
            small_pair,
            small_quad,
            ac,
            teddy,
            fold,
        }
    }

    /// Next leftmost hit at or after `from`. Returns `(start, end)`.
    pub fn find_at(&self, data: &[u8], from: usize) -> Option<(usize, usize)> {
        if from >= data.len() || self.min_len == 0 {
            return None;
        }
        if self.each {
            return self.find_each(data, from);
        }
        if let Some(sp) = self.small_pair {
            return self.find_small_pair(data, from, sp);
        }
        if let Some(teddy) = self.teddy.as_ref() {
            return teddy.find_at(data, from);
        }
        if let Some(ac) = self.ac.as_ref() {
            return ac.find(&data[from..]).map(|m| (from + m.start(), from + m.end()));
        }
        self.find_each(data, from)
    }

    fn find_small_pair(&self, data: &[u8], from: usize, sp: SmallPair) -> Option<(usize, usize)> {
        if from + self.min_len > data.len() {
            return None;
        }
        let starts = data.len() - from - self.min_len + 1;
        if from + sp.c0 + starts > data.len() || from + sp.c1 + starts > data.len() {
            return self.find_each(data, from);
        }
        let a = &data[from + sp.c0..from + sp.c0 + starts];
        let b = &data[from + sp.c1..from + sp.c1 + starts];
        let mut at = 0usize;
        while at < starts {
            let hit = if sp.two {
                crate::simd::next_pair2_hit(a, b, at, sp.a0, sp.b0, sp.a1, sp.b1)
            } else {
                crate::simd::next_pair3_hit(a, b, at, sp.a0, sp.b0, sp.a1, sp.b1, sp.a2, sp.b2)
            };
            if hit >= starts {
                return None;
            }
            let pos = from + hit;
            for needle in &self.needles {
                if needle.is_empty() {
                    continue;
                }
                if lit_holds_fold(data, pos, needle, self.fold) {
                    return Some((pos, pos + needle.len()));
                }
            }
            at = hit + 1;
        }
        None
    }

    fn find_each(&self, data: &[u8], from: usize) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for n in &self.needles {
            if n.is_empty() {
                continue;
            }
            let start = if self.fold {
                find_folded_bytes(data, n, from).unwrap_or(data.len())
            } else {
                let probe = crate::literal::make_lit_probe(n);
                crate::literal::find_lit(data, from, n, probe)
            };
            if start < data.len() {
                let end = start + n.len();
                best = Some(match best {
                    Some((bs, be)) if bs < start || (bs == start && be <= end) => (bs, be),
                    _ => (start, end),
                });
            }
        }
        best
    }

    #[allow(dead_code)]
    pub fn uses_teddy(&self) -> bool {
        self.teddy.is_some()
    }
}

fn lit_holds_fold(data: &[u8], pos: usize, needle: &[u8], fold: bool) -> bool {
    if pos + needle.len() > data.len() {
        return false;
    }
    if !fold {
        return crate::literal::lit_holds(data, pos, needle);
    }
    data[pos..pos + needle.len()]
        .iter()
        .zip(needle.iter())
        .all(|(&h, &n)| h == n || h.to_ascii_lowercase() == n.to_ascii_lowercase())
}

fn find_folded_bytes(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    crate::unicode::find_folded(data, needle, from)
}

fn best_small_pair(needles: &[Vec<u8>], min_len: usize, non_empty: usize) -> Option<SmallPair> {
    let mut idx = [0usize; 3];
    let mut k = 0usize;
    for (i, n) in needles.iter().enumerate() {
        if !n.is_empty() && k < 3 {
            idx[k] = i;
            k += 1;
        }
    }
    if k < 2 {
        return None;
    }
    let two = k == 2;
    let h0 = &needles[idx[0]];
    let h1 = &needles[idx[1]];
    let h2 = if two { h0 } else { &needles[idx[2]] };
    let cap = min_len.min(16);
    let mut best: Option<SmallPair> = None;
    let mut best_score = u64::MAX;
    for c0 in 0..cap {
        for c1 in (c0 + 1)..cap {
            let mut score = byte_freq(h0[c0]).saturating_mul(byte_freq(h0[c1]));
            if h1[c0] != h0[c0] || h1[c1] != h0[c1] {
                score = score.saturating_add(byte_freq(h1[c0]).saturating_mul(byte_freq(h1[c1])));
            }
            if !two && ((h2[c0] != h0[c0] || h2[c1] != h0[c1]) && (h2[c0] != h1[c0] || h2[c1] != h1[c1]))
            {
                score = score.saturating_add(byte_freq(h2[c0]).saturating_mul(byte_freq(h2[c1])));
            }
            if score < best_score {
                best_score = score;
                best = Some(SmallPair {
                    c0,
                    c1,
                    a0: h0[c0],
                    b0: h0[c1],
                    a1: h1[c0],
                    b1: h1[c1],
                    a2: h2[c0],
                    b2: h2[c1],
                    two,
                });
            }
        }
    }
    let _ = non_empty;
    best
}

fn best_small_quad(needles: &[Vec<u8>], min_len: usize) -> Option<SmallQuad> {
    let mut idx = [0usize; 4];
    let mut k = 0usize;
    for (i, n) in needles.iter().enumerate() {
        if !n.is_empty() {
            if k >= 4 {
                return None;
            }
            idx[k] = i;
            k += 1;
        }
    }
    if k != 4 {
        return None;
    }
    let hs: [&[u8]; 4] = [
        &needles[idx[0]],
        &needles[idx[1]],
        &needles[idx[2]],
        &needles[idx[3]],
    ];
    let cap = min_len.min(16);
    let mut best_c0 = 0usize;
    let mut best_c1 = 1usize;
    let mut best_sc = u64::MAX;
    let mut found = false;
    for c0 in 0..cap {
        for c1 in (c0 + 1)..cap {
            let mut sc = 0u64;
            let mut seen: Vec<(u8, u8)> = Vec::new();
            for h in hs {
                let pair = (h[c0], h[c1]);
                if !seen.contains(&pair) {
                    seen.push(pair);
                    sc = sc.saturating_add(byte_freq(pair.0).saturating_mul(byte_freq(pair.1)));
                }
            }
            if !found || sc < best_sc {
                found = true;
                best_sc = sc;
                best_c0 = c0;
                best_c1 = c1;
            }
        }
    }
    if !found {
        return None;
    }
    Some(SmallQuad {
        c0: best_c0,
        c1: best_c1,
        a: [hs[0][best_c0], hs[1][best_c0], hs[2][best_c0], hs[3][best_c0]],
        b: [hs[0][best_c1], hs[1][best_c1], hs[2][best_c1], hs[3][best_c1]],
    })
}

