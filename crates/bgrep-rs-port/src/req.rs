//! Required-literal sets, leading hints, `pick_alt_req_plan`, and suffix checks
//! matching Blood `pkg/regex` analysis and `bgrep` `engine.blood`.

use crate::alt::AltPlan;
use crate::freq::{byte_freq, lit_min_freqs};

const REQ_MAX_ARMS: usize = 8;
const LITERAL_LIMIT: usize = 64;
const LEAD_MAX: usize = 64;

#[derive(Clone, Debug)]
pub struct SuffixCheck {
    pub exact: bool,
    pub min_len: u8,
    pub offs: [u8; 6],
    pub los: [u8; 6],
    pub his: [u8; 6],
    pub n: u8,
}

pub fn suffix_check_ok(data: &[u8], pos: usize, sc: &SuffixCheck) -> bool {
    if pos > data.len() || data.len() - pos < sc.min_len as usize {
        return false;
    }
    for i in 0..sc.n as usize {
        let b = data[pos + sc.offs[i] as usize];
        if b < sc.los[i] || b > sc.his[i] {
            return false;
        }
    }
    true
}

/// Leading literals Blood would put in `info.lead_literals`.
pub fn lead_literals(pattern: &str) -> Vec<Vec<u8>> {
    let bytes = pattern.as_bytes();
    let mut cur: Vec<(Vec<u8>, bool)> = vec![(Vec::new(), true)];
    let _ = lead_walk(bytes, 0, bytes.len(), &mut cur);
    if cur.iter().any(|(t, _)| t.is_empty()) {
        return Vec::new();
    }
    cur.into_iter().map(|(t, _)| t).collect()
}

fn lead_open(cur: &[(Vec<u8>, bool)]) -> usize {
    cur.iter().filter(|(_, o)| *o).count()
}

fn lead_close(cur: &mut [(Vec<u8>, bool)]) {
    for item in cur.iter_mut() {
        item.1 = false;
    }
}

fn lead_walk(bytes: &[u8], mut i: usize, end: usize, cur: &mut Vec<(Vec<u8>, bool)>) -> usize {
    while i < end {
        if lead_open(cur) == 0 {
            return i;
        }
        let b = bytes[i];
        if b == b'^' || b == b'$' {
            if b == b'$' {
                lead_close(cur);
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            if i + 1 >= end {
                lead_close(cur);
                return end;
            }
            let lit = unescape(bytes[i + 1]);
            if lit.is_none() {
                lead_close(cur);
                return i;
            }
            let q = quant_at(bytes, i + 2);
            if q.min == 0 {
                lead_close(cur);
                return i;
            }
            for _ in 0..q.min.min(64) {
                append_byte(cur, lit.unwrap());
            }
            if q.max != Some(q.min) {
                lead_close(cur);
            }
            i = q.next;
            continue;
        }
        if b == b'.' {
            let q = quant_at(bytes, i + 1);
            lead_close(cur);
            return q.next;
        }
        if b == b'[' {
            let Some((class, next)) = parse_class(bytes, i) else {
                lead_close(cur);
                return i;
            };
            let q = quant_at(bytes, next);
            if q.min == 0 {
                lead_close(cur);
                return i;
            }
            if class.len() == 1 {
                for _ in 0..q.min.min(64) {
                    append_byte(cur, class[0]);
                }
            } else if q.min == 1 && q.max == Some(1) {
                if !expand_class(cur, &class) {
                    lead_close(cur);
                    return i;
                }
            } else {
                // Repeat of a multi-byte class: take one expansion then close if unbounded.
                if !expand_class(cur, &class) {
                    lead_close(cur);
                    return i;
                }
                if q.min > 1 || q.max != Some(1) {
                    lead_close(cur);
                }
            }
            if q.max != Some(q.min) {
                lead_close(cur);
            }
            i = q.next;
            continue;
        }
        if b == b'(' {
            let Some((alts, next, _)) = parse_group(bytes, i) else {
                lead_close(cur);
                return i;
            };
            let q = quant_at(bytes, next);
            if q.min == 0 {
                lead_close(cur);
                return i;
            }
            if !expand_alts(cur, bytes, &alts) {
                lead_close(cur);
                return i;
            }
            if q.min > 1 || q.max != Some(q.min) {
                lead_close(cur);
            }
            i = q.next;
            continue;
        }
        if b == b'|' {
            lead_close(cur);
            return i;
        }
        if is_plain(b) {
            let q = quant_at(bytes, i + 1);
            if q.min == 0 {
                lead_close(cur);
                return i;
            }
            for _ in 0..q.min.min(64) {
                append_byte(cur, b);
            }
            if q.max != Some(q.min) {
                lead_close(cur);
            }
            i = q.next;
            continue;
        }
        lead_close(cur);
        return i;
    }
    i
}

fn append_byte(cur: &mut [(Vec<u8>, bool)], b: u8) {
    for item in cur.iter_mut() {
        if item.1 && item.0.len() < LITERAL_LIMIT {
            item.0.push(b);
        } else {
            item.1 = false;
        }
    }
}

fn expand_class(cur: &mut Vec<(Vec<u8>, bool)>, class: &[u8]) -> bool {
    let open = lead_open(cur);
    if class.is_empty() || open == 0 {
        return false;
    }
    if class.len() > 1 && (open > LEAD_MAX / class.len() || cur.len() - open + open * class.len() > LEAD_MAX)
    {
        return false;
    }
    let mut next = Vec::new();
    for (text, open_flag) in cur.iter() {
        if !*open_flag {
            next.push((text.clone(), false));
            continue;
        }
        for &b in class {
            let mut t = text.clone();
            if t.len() < LITERAL_LIMIT {
                t.push(b);
            }
            next.push((t, true));
        }
    }
    if next.len() > LEAD_MAX {
        return false;
    }
    *cur = next;
    true
}

fn expand_alts(cur: &mut Vec<(Vec<u8>, bool)>, bytes: &[u8], alts: &[(usize, usize)]) -> bool {
    let n = alts.len();
    let open = lead_open(cur);
    if n == 0 || open == 0 {
        return false;
    }
    if n > 1 && (n > LEAD_MAX || open > LEAD_MAX / n || cur.len() - open + open * n > LEAD_MAX) {
        return false;
    }
    let mut next = Vec::new();
    for (text, open_flag) in cur.iter() {
        if !*open_flag {
            next.push((text.clone(), false));
            continue;
        }
        for &(lo, hi) in alts {
            let mut sub = vec![(text.clone(), true)];
            lead_walk(bytes, lo, hi, &mut sub);
            if next.len() + sub.len() > LEAD_MAX {
                return false;
            }
            next.extend(sub);
        }
    }
    *cur = next;
    true
}

/// AST-style required literal alternation sets (`2..=8` arms, min length 3).
pub fn required_literal_sets(pattern: &str) -> Vec<Vec<Vec<u8>>> {
    let bytes = pattern.as_bytes();
    let mut out = Vec::new();
    if let Some(whole) = exact_ascii_arms(bytes, 0, bytes.len(), REQ_MAX_ARMS) {
        if whole.len() >= 2 {
            flush_alt_run(&whole, &mut out);
            if !out.is_empty() {
                return out;
            }
        }
    }
    collect_required(bytes, 0, bytes.len(), &mut out);
    out
}

fn collect_required(bytes: &[u8], start: usize, end: usize, out: &mut Vec<Vec<Vec<u8>>>) {
    if out.len() >= 64 {
        return;
    }
    // Top-level `|` means no required set unless the whole pattern is exact arms.
    if has_top_alt(bytes, start, end) {
        if let Some(arms) = exact_ascii_arms(bytes, start, end, REQ_MAX_ARMS) {
            if arms.len() >= 2 {
                flush_alt_run(&arms, out);
            }
        }
        return;
    }
    let mut run: Vec<Vec<u8>> = vec![Vec::new()];
    let mut i = start;
    while i < end {
        if bytes[i] == b'\\' {
            if i + 1 >= end {
                break;
            }
            let Some(lit) = unescape(bytes[i + 1]) else {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                i += 2;
                continue;
            };
            let q = quant_at(bytes, i + 2);
            if q.min == 0 {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                i = q.next;
                continue;
            }
            if !push_repeat_byte(&mut run, lit, q.min) {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                let _ = push_repeat_byte(&mut run, lit, q.min);
            }
            if q.max != Some(q.min) {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
            }
            i = q.next;
            continue;
        }
        if is_plain(bytes[i]) {
            let q = quant_at(bytes, i + 1);
            if q.min == 0 {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                i = q.next;
                continue;
            }
            if !push_repeat_byte(&mut run, bytes[i], q.min) {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                let _ = push_repeat_byte(&mut run, bytes[i], q.min);
            }
            if q.max != Some(q.min) {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
            }
            i = q.next;
            continue;
        }
        if bytes[i] == b'[' {
            let Some((class, next)) = parse_class(bytes, i) else {
                flush_alt_run(&run, out);
                if let Some(next) = skip_class(bytes, i) {
                    i = next;
                    run = vec![Vec::new()];
                    continue;
                }
                break;
            };
            let q = quant_at(bytes, next);
            if q.min == 0 || class.is_empty() {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                i = q.next;
                continue;
            }
            let arms: Vec<Vec<u8>> = class.iter().map(|&b| vec![b]).collect();
            if q.min == q.max.unwrap_or(0) && q.min >= 1 && q.min <= 8 {
                let expanded = repeat_arms(&arms, q.min);
                apply_arms(&mut run, &expanded, bytes, i, q.next, out);
            } else if q.min >= 1 {
                apply_arms(&mut run, &arms, bytes, i, q.next, out);
                if q.max != Some(q.min) {
                    flush_alt_run(&run, out);
                    run = vec![Vec::new()];
                }
            }
            i = q.next;
            continue;
        }
        if bytes[i] == b'(' {
            let Some((alts, next, _)) = parse_group(bytes, i) else {
                flush_alt_run(&run, out);
                break;
            };
            let q = quant_at(bytes, next);
            if q.min == 0 {
                flush_alt_run(&run, out);
                run = vec![Vec::new()];
                i = q.next;
                continue;
            }
            match exact_ascii_arms(bytes, i, next, REQ_MAX_ARMS) {
                Some(arms) if !arms.is_empty() => {
                    if q.min == q.max.unwrap_or(0) && q.min >= 1 && q.min <= 8 {
                        let expanded = repeat_arms(&arms, q.min);
                        apply_arms(&mut run, &expanded, bytes, i, next, out);
                    } else {
                        apply_arms(&mut run, &arms, bytes, i, next, out);
                        if q.max != Some(q.min) {
                            flush_alt_run(&run, out);
                            run = vec![Vec::new()];
                            collect_required_group_body(bytes, &alts, out);
                        }
                    }
                }
                _ => {
                    flush_alt_run(&run, out);
                    run = vec![Vec::new()];
                    collect_required_group_body(bytes, &alts, out);
                }
            }
            i = q.next;
            continue;
        }
        // `.` `*` leftover meta: flush and skip.
        flush_alt_run(&run, out);
        run = vec![Vec::new()];
        if bytes[i] == b'.' {
            i = quant_at(bytes, i + 1).next;
        } else {
            i += 1;
        }
    }
    flush_alt_run(&run, out);
}

fn collect_required_group_body(bytes: &[u8], alts: &[(usize, usize)], out: &mut Vec<Vec<Vec<u8>>>) {
    if alts.len() >= 2 {
        // Recurse into each arm only when the choice itself is not an exact set.
        for &(lo, hi) in alts {
            collect_required(bytes, lo, hi, out);
        }
    } else if let Some(&(lo, hi)) = alts.first() {
        collect_required(bytes, lo, hi, out);
    }
}

fn apply_arms(
    run: &mut Vec<Vec<u8>>,
    arms: &[Vec<u8>],
    _bytes: &[u8],
    _start: usize,
    _end: usize,
    out: &mut Vec<Vec<Vec<u8>>>,
) {
    if arms.is_empty() {
        flush_alt_run(run, out);
        *run = vec![Vec::new()];
        return;
    }
    match arms_product(run, arms) {
        Some(prod) => *run = prod,
        None => {
            flush_alt_run(run, out);
            *run = arms.to_vec();
        }
    }
}

fn push_repeat_byte(run: &mut Vec<Vec<u8>>, b: u8, min: usize) -> bool {
    let reps = min.min(LITERAL_LIMIT);
    for arm in run.iter_mut() {
        if arm.len() + reps > LITERAL_LIMIT {
            return false;
        }
        for _ in 0..reps {
            arm.push(b);
        }
    }
    true
}

fn repeat_arms(arms: &[Vec<u8>], min: usize) -> Vec<Vec<u8>> {
    if min <= 1 {
        return arms.to_vec();
    }
    let mut acc = arms.to_vec();
    for _ in 1..min {
        match arms_product(&acc, arms) {
            Some(p) => acc = p,
            None => return Vec::new(),
        }
    }
    acc
}

fn arms_product(a: &[Vec<u8>], b: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    if a.is_empty() || b.is_empty() || a.len() > REQ_MAX_ARMS || b.len() > REQ_MAX_ARMS / a.len() {
        return None;
    }
    let mut out = Vec::with_capacity(a.len() * b.len());
    for x in a {
        for y in b {
            if x.len() + y.len() > LITERAL_LIMIT {
                return None;
            }
            let mut joined = x.clone();
            joined.extend_from_slice(y);
            if !out.iter().any(|e| e == &joined) {
                if out.len() >= REQ_MAX_ARMS {
                    return None;
                }
                out.push(joined);
            }
        }
    }
    Some(out)
}

fn flush_alt_run(run: &[Vec<u8>], out: &mut Vec<Vec<Vec<u8>>>) {
    if out.len() >= 64 || run.len() < 2 || run.len() > REQ_MAX_ARMS {
        return;
    }
    let mn = run.iter().map(|v| v.len()).min().unwrap_or(0);
    if mn >= 3 {
        out.push(run.to_vec());
    }
}

fn exact_ascii_arms(bytes: &[u8], start: usize, end: usize, max_n: usize) -> Option<Vec<Vec<u8>>> {
    let mut sets = Vec::new();
    collect_exact(bytes, start, end, max_n, &mut sets)?;
    if sets.is_empty() || sets.iter().any(|s| s.is_empty()) {
        None
    } else {
        Some(sets)
    }
}

fn collect_exact(
    bytes: &[u8],
    start: usize,
    end: usize,
    max_n: usize,
    out: &mut Vec<Vec<u8>>,
) -> Option<()> {
    let mut run: Vec<Vec<u8>> = vec![Vec::new()];
    let mut i = start;
    // Split top-level alts.
    if has_top_alt(bytes, start, end) {
        let alts = split_top_alts(bytes, start, end)?;
        let mut all = Vec::new();
        for (lo, hi) in alts {
            let arms = exact_ascii_arms(bytes, lo, hi, max_n)?;
            for a in arms {
                if !all.iter().any(|e| e == &a) {
                    if all.len() >= max_n {
                        return None;
                    }
                    all.push(a);
                }
            }
        }
        *out = all;
        return Some(());
    }
    while i < end {
        if bytes[i] == b'\\' {
            if i + 1 >= end {
                return None;
            }
            let lit = unescape(bytes[i + 1])?;
            let q = quant_at(bytes, i + 2);
            if q.min == 0 || q.max != Some(q.min) || q.min > 8 {
                return None;
            }
            if !push_repeat_byte(&mut run, lit, q.min) {
                return None;
            }
            i = q.next;
            continue;
        }
        if is_plain(bytes[i]) {
            let q = quant_at(bytes, i + 1);
            if q.min == 0 || q.max != Some(q.min) || q.min > 8 {
                return None;
            }
            if !push_repeat_byte(&mut run, bytes[i], q.min) {
                return None;
            }
            i = q.next;
            continue;
        }
        if bytes[i] == b'[' {
            let (class, next) = parse_class(bytes, i)?;
            if class.is_empty() || class.len() > max_n {
                return None;
            }
            let q = quant_at(bytes, next);
            if q.min == 0 || q.max != Some(q.min) || q.min > 8 {
                return None;
            }
            let mut arms: Vec<Vec<u8>> = class.iter().map(|&b| vec![b]).collect();
            if q.min > 1 {
                arms = repeat_arms(&arms, q.min);
                if arms.is_empty() {
                    return None;
                }
            }
            run = arms_product(&run, &arms)?;
            i = q.next;
            continue;
        }
        if bytes[i] == b'(' {
            let (_alts, next, _) = parse_group(bytes, i)?;
            let inner = exact_ascii_arms(bytes, group_inner_start(bytes, i), group_inner_end(bytes, next), max_n)?;
            let q = quant_at(bytes, next);
            if q.min == 0 || q.max != Some(q.min) || q.min > 8 {
                return None;
            }
            let arms = if q.min > 1 {
                let r = repeat_arms(&inner, q.min);
                if r.is_empty() {
                    return None;
                }
                r
            } else {
                inner
            };
            run = arms_product(&run, &arms)?;
            i = q.next;
            continue;
        }
        return None;
    }
    *out = run;
    Some(())
}

fn group_inner_start(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    if i + 1 < bytes.len() && bytes[i] == b'?' && bytes[i + 1] == b':' {
        i += 2;
    }
    i
}

fn group_inner_end(bytes: &[u8], after: usize) -> usize {
    after.saturating_sub(1).min(bytes.len())
}

/// Pick the best required-literal alternation set for a regex hint plan.
pub fn pick_alt_req_plan(sets: &[Vec<Vec<u8>>], hints: &[Vec<u8>]) -> Option<AltPlan> {
    let mut best: Option<AltPlan> = None;
    let mut best_disjoint = false;
    let mut best_n = 0usize;
    let mut best_f = 0u64;
    let mut have = false;
    for set in sets {
        let n = set.len();
        if n < 2 || n > 8 {
            continue;
        }
        if set.iter().any(|a| a.contains(&b'\n')) {
            continue;
        }
        if alts_equal(set, hints) {
            continue;
        }
        let mut worst_f = 0u64;
        for arm in set {
            let (f1, _) = lit_min_freqs(arm);
            if f1 > worst_f {
                worst_f = f1;
            }
        }
        let disjoint = !alts_share_hint_prefix(set, hints);
        let beats = if !have {
            true
        } else if disjoint != best_disjoint {
            disjoint
        } else if n != best_n {
            n < best_n
        } else if worst_f != best_f {
            worst_f < best_f
        } else {
            false
        };
        if beats {
            let plan = AltPlan::build(set.clone());
            if !plan.each {
                best = Some(plan);
                best_disjoint = disjoint;
                best_n = n;
                best_f = worst_f;
                have = true;
            }
        }
    }
    best
}

fn alts_equal(a: &[Vec<u8>], b: &[Vec<u8>]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().all(|x| b.iter().any(|y| y == x)) && b.iter().all(|x| a.iter().any(|y| y == x))
}

fn alts_share_hint_prefix(cands: &[Vec<u8>], hints: &[Vec<u8>]) -> bool {
    cands.iter().all(|cv| {
        hints.iter().any(|hv| !hv.is_empty() && cv.len() >= hv.len() && cv.starts_with(hv))
    })
}

pub fn try_build_suffix_check(body: &str) -> Option<SuffixCheck> {
    let bytes = body.as_bytes();
    let mut sc = SuffixCheck {
        exact: false,
        min_len: 0,
        offs: [0; 6],
        los: [0; 6],
        his: [0; 6],
        n: 0,
    };
    let mut i = 0usize;
    let mut pos = 0usize;
    while i < bytes.len() && pos < 32 {
        let c = bytes[i];
        let (lo, hi, next) = if c == b'\\' && i + 1 < bytes.len() {
            let ec = bytes[i + 1];
            if is_regex_meta(ec) {
                (ec, ec, i + 2)
            } else {
                break;
            }
        } else if c == b'[' && i + 2 < bytes.len() && bytes[i + 1] != b'^' {
            let a = bytes[i + 1];
            if a < 32 || a >= 127 || a == b'\\' || a == b'[' || a == b']' {
                break;
            }
            if bytes[i + 2] == b']' {
                (a, a, i + 3)
            } else if i + 4 < bytes.len() && bytes[i + 2] == b'-' && bytes[i + 4] == b']' {
                let b = bytes[i + 3];
                if b >= a && b < 127 {
                    (a, b, i + 5)
                } else {
                    break;
                }
            } else {
                break;
            }
        } else if c >= 32 && c < 127 && !is_regex_meta(c) {
            (c, c, i + 1)
        } else {
            break;
        };
        i = next;
        let mut min_rep = 1usize;
        let mut is_var = false;
        if i < bytes.len() {
            let qc = bytes[i];
            if qc == b'?' || qc == b'*' {
                break;
            }
            if qc == b'+' {
                is_var = true;
                i += 1;
                if i < bytes.len() && bytes[i] == b'?' {
                    i += 1;
                }
            } else if qc == b'{' {
                let mut k = i + 1;
                let mut mv = 0usize;
                let mut saw = false;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    saw = true;
                    if mv <= 32 {
                        mv = mv * 10 + (bytes[k] - b'0') as usize;
                    }
                    k += 1;
                }
                if !saw || mv == 0 || mv > 32 {
                    break;
                }
                if k < bytes.len() && bytes[k] == b',' {
                    is_var = true;
                    k += 1;
                    while k < bytes.len() && bytes[k].is_ascii_digit() {
                        k += 1;
                    }
                }
                if k >= bytes.len() || bytes[k] != b'}' {
                    break;
                }
                min_rep = mv;
                i = k + 1;
                if i < bytes.len() && bytes[i] == b'?' {
                    i += 1;
                }
            }
        }
        let span = hi - lo;
        for _ in 0..min_rep {
            if pos >= 32 {
                break;
            }
            let cnt = sc.n as usize;
            let mut ins = cnt;
            while ins > 0 && (sc.his[ins - 1] - sc.los[ins - 1]) > span {
                ins -= 1;
            }
            if ins < 6 {
                let mut j = if cnt < 6 { cnt } else { 5 };
                while j > ins {
                    sc.offs[j] = sc.offs[j - 1];
                    sc.los[j] = sc.los[j - 1];
                    sc.his[j] = sc.his[j - 1];
                    j -= 1;
                }
                sc.offs[ins] = pos as u8;
                sc.los[ins] = lo;
                sc.his[ins] = hi;
                if cnt < 6 {
                    sc.n = (cnt + 1) as u8;
                }
            }
            pos += 1;
        }
        if is_var {
            break;
        }
    }
    if sc.n == 0 {
        None
    } else {
        sc.min_len = pos as u8;
        sc.exact = i == bytes.len() && sc.n as usize == pos;
        Some(sc)
    }
}

struct Quant {
    min: usize,
    max: Option<usize>,
    next: usize,
}

fn quant_at(bytes: &[u8], i: usize) -> Quant {
    if i >= bytes.len() {
        return Quant {
            min: 1,
            max: Some(1),
            next: i,
        };
    }
    match bytes[i] {
        b'?' => Quant {
            min: 0,
            max: Some(1),
            next: i + 1 + lazy(bytes, i + 1),
        },
        b'*' => Quant {
            min: 0,
            max: None,
            next: i + 1 + lazy(bytes, i + 1),
        },
        b'+' => Quant {
            min: 1,
            max: None,
            next: i + 1 + lazy(bytes, i + 1),
        },
        b'{' => {
            let mut k = i + 1;
            let mut min = 0usize;
            let mut saw = false;
            while k < bytes.len() && bytes[k].is_ascii_digit() {
                saw = true;
                min = min.saturating_mul(10).saturating_add((bytes[k] - b'0') as usize);
                k += 1;
            }
            if !saw {
                return Quant {
                    min: 1,
                    max: Some(1),
                    next: i,
                };
            }
            let mut max = Some(min);
            if k < bytes.len() && bytes[k] == b',' {
                k += 1;
                if k < bytes.len() && bytes[k].is_ascii_digit() {
                    let mut mv = 0usize;
                    while k < bytes.len() && bytes[k].is_ascii_digit() {
                        mv = mv.saturating_mul(10).saturating_add((bytes[k] - b'0') as usize);
                        k += 1;
                    }
                    max = Some(mv);
                } else {
                    max = None;
                }
            }
            if k < bytes.len() && bytes[k] == b'}' {
                Quant {
                    min,
                    max,
                    next: k + 1 + lazy(bytes, k + 1),
                }
            } else {
                Quant {
                    min: 1,
                    max: Some(1),
                    next: i,
                }
            }
        }
        _ => Quant {
            min: 1,
            max: Some(1),
            next: i,
        },
    }
}

fn lazy(bytes: &[u8], i: usize) -> usize {
    if i < bytes.len() && (bytes[i] == b'?' || bytes[i] == b'+') {
        1
    } else {
        0
    }
}

/// Index after the matching `]` of a character class, including nested `[...]`.
pub(crate) fn skip_class(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let mut i = start + 1;
    let mut depth = 1i32;
    if i < bytes.len() && bytes[i] == b'^' {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b']' {
        i += 1;
    }
    while i < bytes.len() && depth > 0 {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            depth += 1;
        } else if bytes[i] == b']' {
            depth -= 1;
        }
        i += 1;
    }
    if depth == 0 {
        Some(i)
    } else {
        None
    }
}

fn class_has_set_ops(bytes: &[u8], start: usize, end: usize) -> bool {
    let mut i = start;
    while i + 1 < end {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            return true;
        }
        if matches!(bytes[i], b'&' | b'-' | b'~') && bytes[i + 1] == bytes[i] {
            return true;
        }
        i += 1;
    }
    false
}

fn parse_class(bytes: &[u8], start: usize) -> Option<(Vec<u8>, usize)> {
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let end = skip_class(bytes, start)?;
    if class_has_set_ops(bytes, start + 1, end.saturating_sub(1)) {
        return None;
    }
    let mut i = start + 1;
    if i < bytes.len() && bytes[i] == b'^' {
        return None;
    }
    let mut out = Vec::new();
    while i < bytes.len() && bytes[i] != b']' {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let lit = unescape(bytes[i + 1])?;
            out.push(lit);
            i += 2;
            continue;
        }
        if i + 2 < bytes.len() && bytes[i + 1] == b'-' && bytes[i + 2] != b']' {
            let a = bytes[i];
            let b = bytes[i + 2];
            if a > b || b >= 128 || (b - a) > 32 {
                return None;
            }
            for c in a..=b {
                if c == b'\n' {
                    return None;
                }
                out.push(c);
            }
            i += 3;
        } else {
            if bytes[i] >= 128 || bytes[i] == b'\n' {
                return None;
            }
            out.push(bytes[i]);
            i += 1;
        }
        if out.len() > 32 {
            return None;
        }
    }
    if i < bytes.len() && bytes[i] == b']' && !out.is_empty() {
        out.sort_unstable();
        out.dedup();
        Some((out, i + 1))
    } else {
        None
    }
}

fn parse_group(bytes: &[u8], start: usize) -> Option<(Vec<(usize, usize)>, usize, bool)> {
    if start >= bytes.len() || bytes[start] != b'(' {
        return None;
    }
    let mut i = start + 1;
    let mut capturing = true;
    if i < bytes.len() && bytes[i] == b'?' {
        if i + 1 < bytes.len() && bytes[i + 1] == b':' {
            capturing = false;
            i += 2;
        } else {
            return None;
        }
    }
    let inner = i;
    let mut depth = 1usize;
    let mut alts = Vec::new();
    let mut arm = inner;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += if i + 1 < bytes.len() { 2 } else { 1 },
            b'[' => {
                i += 1;
                if i < bytes.len() && bytes[i] == b'^' {
                    i += 1;
                }
                while i < bytes.len() && bytes[i] != b']' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    alts.push((arm, i));
                    return Some((alts, i + 1, capturing));
                }
                i += 1;
            }
            b'|' if depth == 1 => {
                alts.push((arm, i));
                i += 1;
                arm = i;
            }
            _ => i += 1,
        }
    }
    None
}

fn has_top_alt(bytes: &[u8], start: usize, end: usize) -> bool {
    let mut i = start;
    let mut depth = 0usize;
    while i < end {
        match bytes[i] {
            b'\\' => i += if i + 1 < end { 2 } else { 1 },
            b'[' => {
                i += 1;
                while i < end && bytes[i] != b']' {
                    if bytes[i] == b'\\' && i + 1 < end {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i < end {
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'|' if depth == 0 => return true,
            _ => i += 1,
        }
    }
    false
}

fn split_top_alts(bytes: &[u8], start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    let mut alts = Vec::new();
    let mut i = start;
    let mut depth = 0usize;
    let mut arm = start;
    while i < end {
        match bytes[i] {
            b'\\' => i += if i + 1 < end { 2 } else { 1 },
            b'[' => {
                i += 1;
                while i < end && bytes[i] != b']' {
                    if bytes[i] == b'\\' && i + 1 < end {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i < end {
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'|' if depth == 0 => {
                alts.push((arm, i));
                i += 1;
                arm = i;
            }
            _ => i += 1,
        }
    }
    alts.push((arm, end));
    Some(alts)
}

fn unescape(b: u8) -> Option<u8> {
    match b {
        b'n' | b'r' | b't' | b'0' => None,
        b'd' | b'D' | b'w' | b'W' | b's' | b'S' | b'b' | b'B' | b'A' | b'z' | b'Z' => None,
        other => Some(other),
    }
}

fn is_plain(b: u8) -> bool {
    !matches!(
        b,
        b'\\' | b'.' | b'+' | b'*' | b'?' | b'(' | b')' | b'|' | b'[' | b']' | b'{' | b'}' | b'^' | b'$'
    )
}

fn is_regex_meta(b: u8) -> bool {
    matches!(
        b,
        b'\\' | b'.' | b'+' | b'*' | b'?' | b'(' | b')' | b'|' | b'[' | b']' | b'{' | b'}' | b'^' | b'$'
    )
}

pub fn any_has_nl(needles: &[Vec<u8>]) -> bool {
    needles.iter().any(|n| n.contains(&b'\n'))
}

#[allow(dead_code)]
fn _freq_keep(b: u8) -> u64 {
    byte_freq(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn as_str(set: &[Vec<u8>]) -> Vec<String> {
        set.iter()
            .map(|v| String::from_utf8(v.clone()).unwrap())
            .collect()
    }

    #[test]
    fn benchmark_required_set_is_ms8_ms9() {
        let sets = required_literal_sets(r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}");
        assert!(!sets.is_empty());
        let last = sets.last().unwrap();
        assert_eq!(as_str(last), vec!["ms=8".to_string(), "ms=9".to_string()]);
    }

    #[test]
    fn benchmark_lead_hints_are_svc_00_15() {
        let hints = lead_literals(r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}");
        let got = as_str(&hints);
        let expect: Vec<String> = (0..=15).map(|n| format!("svc-{n:02}")).collect();
        assert_eq!(got, expect);
    }

    #[test]
    fn pick_prefers_ms_over_svc_prefix() {
        let sets = vec![
            vec![b"svc-0".to_vec(), b"svc-1".to_vec()],
            vec![b"ms=8".to_vec(), b"ms=9".to_vec()],
        ];
        let hints = vec![b"svc-".to_vec()];
        let plan = pick_alt_req_plan(&sets, &hints).expect("plan");
        assert_eq!(plan.needles, vec![b"ms=8".to_vec(), b"ms=9".to_vec()]);
    }
}
