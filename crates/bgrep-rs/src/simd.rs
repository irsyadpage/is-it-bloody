//! AVX2 newline, byte, and pair kernels matching Blood `bgrep`, with a
//! scalar/`memchr` fallback when AVX2 is unavailable.

const NL: u8 = b'\n';

#[inline]
pub fn avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// First newline in `data[from..]`, or `data.len()` when none is present.
#[inline]
pub fn find_nl(data: &[u8], from: usize) -> usize {
    find_nl_in(data, from, data.len())
}

/// First newline in `data[from..to]`, or `to` when none is present.
#[inline]
pub fn find_nl_in(data: &[u8], from: usize, to: usize) -> usize {
    if from >= to || to > data.len() {
        return to.min(data.len());
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return find_nl_avx2(data, from, to);
        }
    }
    find_nl_scalar(data, from, to)
}

/// Count newlines in `data[from..to]`.
#[inline]
pub fn count_nl_between(data: &[u8], from: usize, to: usize) -> u64 {
    if from >= to || to > data.len() {
        return 0;
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return count_nl_avx2(data, from, to);
        }
    }
    count_nl_scalar(data, from, to)
}

#[inline]
pub fn count_nl(data: &[u8]) -> u64 {
    count_nl_between(data, 0, data.len())
}

/// First occurrence of `byte` in `data[from..]`, or `data.len()`.
#[inline]
pub fn find_byte(data: &[u8], from: usize, byte: u8) -> usize {
    if from >= data.len() {
        return data.len();
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return find_byte_avx2(data, from, byte);
        }
    }
    memchr::memchr(byte, &data[from..])
        .map(|i| from + i)
        .unwrap_or(data.len())
}

/// First start `s` in `from..starts` where `a[s]==c1` and `b[s]==c2`.
/// `a` and `b` are equal-length probe columns.
#[inline]
pub fn next_pair_hit(a: &[u8], b: &[u8], from: usize, c1: u8, c2: u8) -> usize {
    let n = a.len().min(b.len());
    if from >= n {
        return n;
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return next_pair_hit_avx2(a, b, from, c1, c2);
        }
    }
    next_pair_hit_scalar(a, b, from, c1, c2)
}

/// First start where either `(a,b)==(a0,b0)` or `(a,b)==(a1,b1)`.
#[inline]
pub fn next_pair2_hit(a: &[u8], b: &[u8], from: usize, a0: u8, b0: u8, a1: u8, b1: u8) -> usize {
    let n = a.len().min(b.len());
    if from >= n {
        return n;
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return next_pair2_hit_avx2(a, b, from, a0, b0, a1, b1);
        }
    }
    next_pair2_hit_scalar(a, b, from, a0, b0, a1, b1)
}

/// First start where any of three pair branches match.
#[inline]
pub fn next_pair3_hit(
    a: &[u8],
    b: &[u8],
    from: usize,
    a0: u8,
    b0: u8,
    a1: u8,
    b1: u8,
    a2: u8,
    b2: u8,
) -> usize {
    let n = a.len().min(b.len());
    if from >= n {
        return n;
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return next_pair3_hit_avx2(a, b, from, a0, b0, a1, b1, a2, b2);
        }
    }
    next_pair3_hit_scalar(a, b, from, a0, b0, a1, b1, a2, b2)
}

/// First start `s` in `from..a.len()` where `a[s]==c`.
#[inline]
pub fn next_byte_hit(a: &[u8], from: usize, c: u8) -> usize {
    if from >= a.len() {
        return a.len();
    }
    if avx2() {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            return next_byte_hit_avx2(a, from, c);
        }
    }
    memchr::memchr(c, &a[from..])
        .map(|i| from + i)
        .unwrap_or(a.len())
}

pub fn find_nl_scalar(data: &[u8], from: usize, to: usize) -> usize {
    memchr::memchr(NL, &data[from..to])
        .map(|i| from + i)
        .unwrap_or(to)
}

pub fn count_nl_scalar(data: &[u8], from: usize, to: usize) -> u64 {
    memchr::memchr_iter(NL, &data[from..to]).count() as u64
}

fn next_pair_hit_scalar(a: &[u8], b: &[u8], from: usize, c1: u8, c2: u8) -> usize {
    let n = a.len().min(b.len());
    let mut at = from;
    while at < n {
        if a[at] == c1 && b[at] == c2 {
            return at;
        }
        at += 1;
    }
    n
}

fn next_pair2_hit_scalar(
    a: &[u8],
    b: &[u8],
    from: usize,
    a0: u8,
    b0: u8,
    a1: u8,
    b1: u8,
) -> usize {
    let n = a.len().min(b.len());
    let mut at = from;
    while at < n {
        if (a[at] == a0 && b[at] == b0) || (a[at] == a1 && b[at] == b1) {
            return at;
        }
        at += 1;
    }
    n
}

fn next_pair3_hit_scalar(
    a: &[u8],
    b: &[u8],
    from: usize,
    a0: u8,
    b0: u8,
    a1: u8,
    b1: u8,
    a2: u8,
    b2: u8,
) -> usize {
    let n = a.len().min(b.len());
    let mut at = from;
    while at < n {
        if (a[at] == a0 && b[at] == b0)
            || (a[at] == a1 && b[at] == b1)
            || (a[at] == a2 && b[at] == b2)
        {
            return at;
        }
        at += 1;
    }
    n
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_nl_avx2(data: &[u8], from: usize, to: usize) -> usize {
    use std::arch::x86_64::*;
    let s = &data[from..to];
    let len = s.len();
    let vnl = _mm256_set1_epi8(NL as i8);
    let mut at = 0usize;
    while len - at >= 32 {
        let v = _mm256_loadu_si256(s.as_ptr().add(at) as *const __m256i);
        let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vnl)) as u32;
        if m != 0 {
            return from + at + m.trailing_zeros() as usize;
        }
        at += 32;
    }
    if at < len {
        if len >= 32 {
            let base = len - 32;
            let v = _mm256_loadu_si256(s.as_ptr().add(base) as *const __m256i);
            let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vnl)) as u32 as u64;
            let bits = m >> (at - base);
            if bits != 0 {
                return from + at + bits.trailing_zeros() as usize;
            }
            return to;
        } else if to >= 32 {
            let base = to - 32;
            let v = _mm256_loadu_si256(data.as_ptr().add(base) as *const __m256i);
            let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vnl)) as u32 as u64;
            let bits = m >> (from + at - base);
            if bits != 0 {
                return from + at + bits.trailing_zeros() as usize;
            }
            return to;
        }
        while at < len {
            if s[at] == NL {
                return from + at;
            }
            at += 1;
        }
    }
    to
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn count_nl_avx2(data: &[u8], from: usize, to: usize) -> u64 {
    use std::arch::x86_64::*;
    let s = &data[from..to];
    let len = s.len();
    let vnl = _mm256_set1_epi8(NL as i8);
    let mut at = 0usize;
    let mut n = 0u64;
    if len >= 64 {
        let limit64 = len - 64;
        while at <= limit64 {
            let v0 = _mm256_loadu_si256(s.as_ptr().add(at) as *const __m256i);
            let v1 = _mm256_loadu_si256(s.as_ptr().add(at + 32) as *const __m256i);
            let m0 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v0, vnl)) as u32 as u64;
            let m1 = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v1, vnl)) as u32 as u64;
            n += (m0 | (m1 << 32)).count_ones() as u64;
            at += 64;
        }
    }
    while len - at >= 32 {
        let v = _mm256_loadu_si256(s.as_ptr().add(at) as *const __m256i);
        let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vnl)) as u32;
        n += m.count_ones() as u64;
        at += 32;
    }
    if at < len {
        if len >= 32 {
            let base = len - 32;
            let v = _mm256_loadu_si256(s.as_ptr().add(base) as *const __m256i);
            let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vnl)) as u32 as u64;
            n += (m >> (at - base)).count_ones() as u64;
        } else if to >= 32 {
            let base = to - 32;
            let v = _mm256_loadu_si256(data.as_ptr().add(base) as *const __m256i);
            let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vnl)) as u32 as u64;
            n += (m >> (from + at - base)).count_ones() as u64;
        } else {
            while at < len {
                if s[at] == NL {
                    n += 1;
                }
                at += 1;
            }
        }
    }
    n
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_byte_avx2(data: &[u8], from: usize, byte: u8) -> usize {
    next_byte_hit_avx2(&data[from..], 0, byte) + from
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn next_byte_hit_avx2(a: &[u8], from: usize, c: u8) -> usize {
    use std::arch::x86_64::*;
    let n = a.len();
    let mut at = from;
    let vc = _mm256_set1_epi8(c as i8);
    if n >= 256 && at <= n - 256 {
        let limit256 = n - 256;
        while at <= limit256 {
            let mut masks = [0u32; 8];
            let mut any = 0u32;
            for k in 0..8 {
                let v = _mm256_loadu_si256(a.as_ptr().add(at + k * 32) as *const __m256i);
                masks[k] = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vc)) as u32;
                any |= masks[k];
            }
            if any != 0 {
                for k in 0..8 {
                    if masks[k] != 0 {
                        return at + k * 32 + masks[k].trailing_zeros() as usize;
                    }
                }
            }
            at += 256;
        }
    }
    while n - at >= 32 {
        let v = _mm256_loadu_si256(a.as_ptr().add(at) as *const __m256i);
        let m = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, vc)) as u32;
        if m != 0 {
            return at + m.trailing_zeros() as usize;
        }
        at += 32;
    }
    while at < n {
        if a[at] == c {
            return at;
        }
        at += 1;
    }
    n
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn next_pair_hit_avx2(a: &[u8], b: &[u8], from: usize, c1: u8, c2: u8) -> usize {
    use std::arch::x86_64::*;
    let n = a.len().min(b.len());
    if from >= n {
        return n;
    }
    let mut at = from;
    let vc1 = _mm256_set1_epi8(c1 as i8);
    let vc2 = _mm256_set1_epi8(c2 as i8);
    if n >= 64 && at <= n - 64 {
        let limit64 = n - 64;
        while at <= limit64 {
            let h0 = _mm256_and_si256(
                _mm256_cmpeq_epi8(
                    _mm256_loadu_si256(a.as_ptr().add(at) as *const __m256i),
                    vc1,
                ),
                _mm256_cmpeq_epi8(
                    _mm256_loadu_si256(b.as_ptr().add(at) as *const __m256i),
                    vc2,
                ),
            );
            let h1 = _mm256_and_si256(
                _mm256_cmpeq_epi8(
                    _mm256_loadu_si256(a.as_ptr().add(at + 32) as *const __m256i),
                    vc1,
                ),
                _mm256_cmpeq_epi8(
                    _mm256_loadu_si256(b.as_ptr().add(at + 32) as *const __m256i),
                    vc2,
                ),
            );
            let m0 = _mm256_movemask_epi8(h0) as u32 as u64;
            let m1 = _mm256_movemask_epi8(h1) as u32 as u64;
            let lo = m0 | (m1 << 32);
            if lo != 0 {
                return at + lo.trailing_zeros() as usize;
            }
            at += 64;
        }
    }
    while n - at >= 32 {
        let h = _mm256_and_si256(
            _mm256_cmpeq_epi8(
                _mm256_loadu_si256(a.as_ptr().add(at) as *const __m256i),
                vc1,
            ),
            _mm256_cmpeq_epi8(
                _mm256_loadu_si256(b.as_ptr().add(at) as *const __m256i),
                vc2,
            ),
        );
        let m = _mm256_movemask_epi8(h) as u32;
        if m != 0 {
            return at + m.trailing_zeros() as usize;
        }
        at += 32;
    }
    next_pair_hit_scalar(a, b, at, c1, c2)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn next_pair2_hit_avx2(
    a: &[u8],
    b: &[u8],
    from: usize,
    a0: u8,
    b0: u8,
    a1: u8,
    b1: u8,
) -> usize {
    use std::arch::x86_64::*;
    let n = a.len().min(b.len());
    if from >= n {
        return n;
    }
    let mut at = from;
    let va0 = _mm256_set1_epi8(a0 as i8);
    let vb0 = _mm256_set1_epi8(b0 as i8);
    let va1 = _mm256_set1_epi8(a1 as i8);
    let vb1 = _mm256_set1_epi8(b1 as i8);
    while n - at >= 32 {
        let va = _mm256_loadu_si256(a.as_ptr().add(at) as *const __m256i);
        let vb = _mm256_loadu_si256(b.as_ptr().add(at) as *const __m256i);
        let h0 = _mm256_and_si256(_mm256_cmpeq_epi8(va, va0), _mm256_cmpeq_epi8(vb, vb0));
        let h1 = _mm256_and_si256(_mm256_cmpeq_epi8(va, va1), _mm256_cmpeq_epi8(vb, vb1));
        let m = _mm256_movemask_epi8(_mm256_or_si256(h0, h1)) as u32;
        if m != 0 {
            return at + m.trailing_zeros() as usize;
        }
        at += 32;
    }
    next_pair2_hit_scalar(a, b, at, a0, b0, a1, b1)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn next_pair3_hit_avx2(
    a: &[u8],
    b: &[u8],
    from: usize,
    a0: u8,
    b0: u8,
    a1: u8,
    b1: u8,
    a2: u8,
    b2: u8,
) -> usize {
    use std::arch::x86_64::*;
    let n = a.len().min(b.len());
    if from >= n {
        return n;
    }
    let mut at = from;
    let va0 = _mm256_set1_epi8(a0 as i8);
    let vb0 = _mm256_set1_epi8(b0 as i8);
    let va1 = _mm256_set1_epi8(a1 as i8);
    let vb1 = _mm256_set1_epi8(b1 as i8);
    let va2 = _mm256_set1_epi8(a2 as i8);
    let vb2 = _mm256_set1_epi8(b2 as i8);
    while n - at >= 32 {
        let va = _mm256_loadu_si256(a.as_ptr().add(at) as *const __m256i);
        let vb = _mm256_loadu_si256(b.as_ptr().add(at) as *const __m256i);
        let h0 = _mm256_and_si256(_mm256_cmpeq_epi8(va, va0), _mm256_cmpeq_epi8(vb, vb0));
        let h1 = _mm256_and_si256(_mm256_cmpeq_epi8(va, va1), _mm256_cmpeq_epi8(vb, vb1));
        let h2 = _mm256_and_si256(_mm256_cmpeq_epi8(va, va2), _mm256_cmpeq_epi8(vb, vb2));
        let m = _mm256_movemask_epi8(_mm256_or_si256(_mm256_or_si256(h0, h1), h2)) as u32;
        if m != 0 {
            return at + m.trailing_zeros() as usize;
        }
        at += 32;
    }
    next_pair3_hit_scalar(a, b, at, a0, b0, a1, b1, a2, b2)
}

/// Count lines that contain `needle`, using AVX2 to find the first needle byte.
pub fn count_lit_lines(data: &[u8], needle: &[u8]) -> Option<u64> {
    if needle.len() < 2 || needle.len() > 16 || data.len() < needle.len() {
        return None;
    }
    if !avx2() {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        return Some(count_lit_lines_avx2(data, needle));
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (data, needle);
        None
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn count_lit_lines_avx2(data: &[u8], needle: &[u8]) -> u64 {
    use std::arch::x86_64::*;
    let n = needle.len();
    let last = data.len() - n;
    let first = _mm256_set1_epi8(needle[0] as i8);
    let mut count = 0u64;
    let mut pos = 0usize;
    while pos <= last {
        if last - pos + 1 >= 32 {
            let v = _mm256_loadu_si256(data.as_ptr().add(pos) as *const __m256i);
            let mut mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, first)) as u32;
            let base = pos;
            pos += 32;
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let at = base + bit;
                if at > last {
                    continue;
                }
                if data[at + 1..at + n] == needle[1..] {
                    count += 1;
                    let nl = find_nl(data, at + n);
                    if nl >= data.len() {
                        return count;
                    }
                    pos = nl + 1;
                    break;
                }
            }
            continue;
        }
        if data[pos] == needle[0] && data[pos + 1..pos + n] == needle[1..] {
            count += 1;
            let nl = find_nl(data, pos + n);
            if nl >= data.len() {
                return count;
            }
            pos = nl + 1;
        } else {
            pos += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avx2_newline_find_matches_scalar() {
        let mut data = Vec::new();
        for i in 0..400 {
            if i % 7 == 0 || i == 399 {
                data.push(b'\n');
            } else {
                data.push(b'a' + (i % 26) as u8);
            }
        }
        for from in 0..data.len() {
            for to in from..=data.len() {
                let scalar = find_nl_scalar(&data, from, to);
                let got = find_nl_in(&data, from, to);
                assert_eq!(got, scalar, "from={from} to={to}");
            }
        }
        assert_eq!(find_nl_in(b"", 0, 0), 0);
        assert_eq!(find_nl_in(b"abc", 0, 3), 3);
        assert_eq!(find_nl_in(b"ab\nc", 0, 4), 2);
    }

    #[test]
    fn avx2_newline_count_matches_scalar() {
        let mut data = vec![b'x'; 9000];
        for i in (0..data.len()).step_by(11) {
            data[i] = b'\n';
        }
        assert_eq!(
            count_nl_between(&data, 0, data.len()),
            count_nl_scalar(&data, 0, data.len())
        );
        assert_eq!(count_nl_between(&data, 3, 100), count_nl_scalar(&data, 3, 100));
    }
}
