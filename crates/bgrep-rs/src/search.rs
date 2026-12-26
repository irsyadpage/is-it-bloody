//! Search one file buffer and write matching lines or counts.
//!
//! Literal search reuses a thread-local finder. Regex search can skip lines
//! that do not contain the prefilter extracted from the pattern.

use std::cell::RefCell;

use crate::cli::Mode;
use crate::matcher::Matcher;
use crate::output::OutBuf;

thread_local! {
    static COUNT_SIMD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static COUNT_WINDOW: RefCell<Vec<u8>> = RefCell::new(vec![0u8; 512 * 1024]);
    static COUNT_CARRY: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(4096));
    static FINDER: RefCell<Option<(Vec<u8>, memchr::memmem::Finder<'static>)>> =
        RefCell::new(None);
    static PREFILTER_FINDERS: RefCell<Option<(Vec<Vec<u8>>, Vec<memchr::memmem::Finder<'static>>)>> =
        RefCell::new(None);
    static PREFILTER_AC: RefCell<Option<(Vec<Vec<u8>>, aho_corasick::AhoCorasick)>> =
        RefCell::new(None);
}

/// Small prefilter sets are faster as independent `memmem` scans than as a
/// freshly built Aho-Corasick automaton. Larger sets keep the automaton.
const MEMMEM_PREFILTER_LIMIT: usize = 4;

fn with_literal_finder<T>(needle: &[u8], f: impl FnOnce(&memchr::memmem::Finder<'_>) -> T) -> T {
    FINDER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let rebuild = slot
            .as_ref()
            .map(|(cached, _)| cached.as_slice() != needle)
            .unwrap_or(true);
        if rebuild {
            let owned = needle.to_vec();
            let finder = memchr::memmem::Finder::new(&owned).into_owned();
            *slot = Some((owned, finder));
        }
        f(&slot.as_ref().unwrap().1)
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchStats {
    pub matched: bool,
    pub count: u64,
}

pub fn search_buf(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
) -> SearchStats {
    search_buf_from(
        data,
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        1,
        out,
    )
}

pub fn search_buf_from(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    if data.is_empty() {
        return SearchStats::default();
    }
    if let Some(needle) = matcher.literal() {
        return search_literal(
            data, needle, mode, line_number, with_filename, path, first_line, out,
        );
    }
    if let Some(re) = matcher.regex() {
        return search_regex(
            data,
            re,
            matcher.prefilters(),
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
        );
    }
    search_lines(
        data, matcher, mode, line_number, with_filename, path, first_line, out,
    )
}

const PREAD_WINDOW: usize = 256 * 1024;
const PAR_COUNT_WINDOW: usize = 256 * 1024;
const PREAD_COUNT_MIN: u64 = 2 * 1024 * 1024;

/// Count matching lines in a large file without mapping the whole file.
/// Each worker streams 256 KiB `pread` windows and keeps only a partial line.
pub fn count_path_parallel(
    path: &std::path::Path,
    matcher: &Matcher,
    threads: usize,
) -> std::io::Result<SearchStats> {
    count_path_parallel_checked(path, matcher, threads).map(|(stats, _)| stats)
}

pub fn count_path_parallel_checked(
    path: &std::path::Path,
    matcher: &Matcher,
    threads: usize,
) -> std::io::Result<(SearchStats, bool)> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    if size < PREAD_COUNT_MIN {
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut &file, &mut data)?;
        let binary = crate::fileio::looks_binary(&data);
        return Ok((count_stats(&data, matcher), binary));
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_WILLNEED);
        }
    }
    let threads = threads.max(1);
    if threads == 1 {
        let (count, binary) = count_read_all(file, matcher)?;
        return Ok((
            SearchStats {
                matched: count > 0,
                count,
            },
            binary,
        ));
    }
    let ranges = split_line_ranges(&file, size, threads.saturating_mul(2).max(threads))?;
    let mut prefix = [0u8; 64 * 1024];
    let prefix_len = crate::fileio::pread_fill(&file, 0, &mut prefix)?;
    let binary = crate::fileio::looks_binary(&prefix[..prefix_len]);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let sum = std::sync::atomic::AtomicU64::new(0);
    let file_ref = &file;
    let ranges_ref = &ranges;
    let next_ref = &next;
    let sum_ref = &sum;
    std::thread::scope(|scope| {
        let spawned = threads.saturating_sub(1);
        for _ in 0..spawned {
            scope.spawn(move || {
                loop {
                    let index = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&(start, end)) = ranges_ref.get(index) else {
                        break;
                    };
                    let count = count_read_range(file_ref, start, end, matcher).unwrap_or(0);
                    sum_ref.fetch_add(count, std::sync::atomic::Ordering::Relaxed);
                }
            });
        }
        loop {
            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(&(start, end)) = ranges.get(index) else {
                break;
            };
            let count = count_read_range(&file, start, end, matcher).unwrap_or(0);
            sum.fetch_add(count, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let total = sum.load(std::sync::atomic::Ordering::Relaxed);
    Ok((
        SearchStats {
            matched: total > 0,
            count: total,
        },
        binary,
    ))
}

fn count_stats(data: &[u8], matcher: &Matcher) -> SearchStats {
    let count = count_buf(data, matcher);
    SearchStats {
        matched: count > 0,
        count,
    }
}

fn count_buf(data: &[u8], matcher: &Matcher) -> u64 {
    if data.is_empty() {
        return 0;
    }
    if let Some(needle) = matcher.literal() {
        return count_literal(data, needle);
    }
    if let Some(re) = matcher.regex() {
        return count_regex(data, re, matcher.prefilters());
    }
    let mut sink = OutBuf::new();
    search_buf(data, matcher, Mode::Count, false, false, "", &mut sink).count
}

pub fn peek_binary_prefix(path: &std::path::Path) -> std::io::Result<bool> {
    Ok(peek_prefix_flags(path)?.0)
}

pub fn peek_prefix_flags(path: &std::path::Path) -> std::io::Result<(bool, bool)> {
    let file = std::fs::File::open(path)?;
    let mut buf = [0u8; 64 * 1024];
    let n = crate::fileio::pread_fill(&file, 0, &mut buf)?;
    Ok((
        crate::fileio::looks_binary(&buf[..n]),
        crate::encoding::has_bom(&buf[..n]),
    ))
}

fn split_line_ranges(
    file: &std::fs::File,
    size: u64,
    threads: usize,
) -> std::io::Result<Vec<(u64, u64)>> {
    let mut ranges = Vec::with_capacity(threads);
    let mut cur = 0u64;
    let step = size / threads as u64;
    for k in 1..threads {
        let target = k as u64 * step;
        if target <= cur || target >= size {
            continue;
        }
        let cut = align_to_line(file, target, size)?;
        if cut > cur {
            ranges.push((cur, cut));
            cur = cut;
        }
    }
    if cur < size {
        ranges.push((cur, size));
    }
    Ok(ranges)
}

fn align_to_line(file: &std::fs::File, target: u64, size: u64) -> std::io::Result<u64> {
    let mut probe = [0u8; 4096];
    let mut off = target;
    while off < size {
        let want = ((size - off) as usize).min(probe.len());
        let n = crate::fileio::pread_fill(file, off, &mut probe[..want])?;
        if n == 0 {
            return Ok(size);
        }
        if let Some(i) = memchr::memchr(b'\n', &probe[..n]) {
            return Ok(off + i as u64 + 1);
        }
        off += n as u64;
    }
    Ok(size)
}

fn count_read_all(mut file: std::fs::File, matcher: &Matcher) -> std::io::Result<(u64, bool)> {
    #[cfg(unix)]
    if let Ok(map) = unsafe { memmap2::Mmap::map(&file) } {
        let binary = crate::fileio::looks_binary(&map[..map.len().min(64 * 1024)]);
        let mut carry = Vec::new();
        let mut total = 0u64;
        let mut pos = 0usize;
        while pos < map.len() {
            let end = (pos + PREAD_WINDOW).min(map.len());
            total += count_window_lines(&map[pos..end], &mut carry, matcher, end == map.len());
            discard_mapped_pages(&map[pos..end]);
            pos = end;
        }
        if !carry.is_empty() {
            total += count_buf(&carry, matcher);
        }
        return Ok((total, binary));
    }
    COUNT_WINDOW.with(|slot| {
        let mut window = slot.borrow_mut();
        // One extra line of slack lets a partial line stay at the front of the
        // buffer, so the next read appends without copying the whole window.
        let window_read = PREAD_WINDOW;
        let cap = window_read + 64 * 1024;
        if window.len() < cap {
            window.resize(cap, 0);
        }
        let mut filled = 0usize;
        let mut total = 0u64;
        let mut binary = false;
        let mut checked = false;
        loop {
            let n = std::io::Read::read(&mut file, &mut window[filled..filled + window_read])?;
            if n == 0 {
                break;
            }
            if !checked {
                let probe = (filled + n).min(64 * 1024);
                binary = crate::fileio::looks_binary(&window[..probe]);
                checked = true;
            }
            filled += n;
            let use_len = match memchr::memrchr(b'\n', &window[..filled]) {
                Some(i) => i + 1,
                None => 0,
            };
            if use_len > 0 {
                total += count_buf(&window[..use_len], matcher);
            }
            if use_len < filled {
                window.copy_within(use_len..filled, 0);
            }
            filled -= use_len;
            if filled + window_read > window.len() {
                window.resize(filled + window_read, 0);
            }
        }
        if filled > 0 {
            total += count_buf(&window[..filled], matcher);
        }
        Ok((total, binary))
    })
}

fn count_mapped_range(data: &[u8], matcher: &Matcher) -> u64 {
    let mut carry = Vec::new();
    let mut total = 0u64;
    let mut pos = 0usize;
    while pos < data.len() {
        let end = (pos + PREAD_WINDOW).min(data.len());
        total += count_window_lines(&data[pos..end], &mut carry, matcher, end == data.len());
        discard_mapped_pages(&data[pos..end]);
        pos = end;
    }
    if !carry.is_empty() {
        total += count_buf(&carry, matcher);
    }
    total
}

fn discard_mapped_pages(data: &[u8]) {
    #[cfg(unix)]
    {
        if data.is_empty() {
            return;
        }
        let page = 4096usize;
        let start = data.as_ptr() as usize;
        let aligned = start & !(page - 1);
        let end = start + data.len();
        let len = end.saturating_sub(aligned);
        unsafe {
            libc::madvise(aligned as *mut libc::c_void, len, libc::MADV_DONTNEED);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = data;
    }
}

fn count_read_range_checked(
    file: &std::fs::File,
    start: u64,
    end: u64,
    matcher: &Matcher,
) -> std::io::Result<(u64, bool)> {
    // The first window already contains the binary prefix, so the count path
    // does not need a separate 64 KiB probe.
    COUNT_WINDOW.with(|slot| {
        let mut window = slot.borrow_mut();
        window.clear();
        let have = window.capacity();
        if have < PREAD_WINDOW {
            window.reserve(PREAD_WINDOW - have);
        }
        let mut carry = Vec::new();
        let mut pos = start;
        let mut total = 0u64;
        let mut binary = false;
        let mut checked = false;
        while pos < end {
            let want = ((end - pos) as usize).min(PREAD_WINDOW);
            window.clear();
            let dst = unsafe {
                std::slice::from_raw_parts_mut(
                    window.spare_capacity_mut().as_mut_ptr().cast::<u8>(),
                    want,
                )
            };
            let n = crate::fileio::pread_fill(file, pos, dst)?;
            unsafe {
                window.set_len(n);
            }
            if n == 0 {
                break;
            }
            if !checked {
                let probe = n.min(64 * 1024);
                binary = crate::fileio::looks_binary(&window[..probe]);
                checked = true;
            }
            pos += n as u64;
            total += count_window_lines(&window[..n], &mut carry, matcher, pos >= end);
        }
        if !carry.is_empty() {
            total += count_buf(&carry, matcher);
        }
        Ok((total, binary))
    })
}

#[cfg(unix)]
fn count_mapped_slice_range(map: &[u8], start: u64, end: u64, matcher: &Matcher) -> u64 {
    let start = start as usize;
    let end = (end as usize).min(map.len());
    if start >= end {
        return 0;
    }
    let mut carry = Vec::new();
    let mut pos = start;
    let mut total = 0u64;
    while pos < end {
        let chunk_end = (pos + PAR_COUNT_WINDOW).min(end);
        let window = &map[pos..chunk_end];
        let last = chunk_end >= end;
        total += count_window_lines(window, &mut carry, matcher, last);
        discard_interior_pages(window);
        pos = chunk_end;
    }
    if !carry.is_empty() {
        total += count_buf(&carry, matcher);
    }
    total
}

#[cfg(unix)]
fn discard_interior_pages(data: &[u8]) {
    if data.len() < 8192 {
        return;
    }
    let page = 4096usize;
    let start = data.as_ptr() as usize;
    let end = start + data.len();
    let aligned = (start + page - 1) & !(page - 1);
    let aligned_end = end & !(page - 1);
    if aligned_end > aligned {
        unsafe {
            libc::madvise(
                aligned as *mut libc::c_void,
                aligned_end - aligned,
                libc::MADV_DONTNEED,
            );
        }
    }
}

fn count_map_range(
    file: &std::fs::File,
    start: u64,
    end: u64,
    matcher: &Matcher,
) -> std::io::Result<u64> {
    #[cfg(not(unix))]
    {
        return count_read_range(file, start, end, matcher);
    }
    #[cfg(unix)]
    {
        if start >= end {
            return Ok(0);
        }
        COUNT_CARRY.with(|carry_slot| {
            let mut carry = carry_slot.borrow_mut();
            carry.clear();
            let mut pos = start;
            let mut total = 0u64;
            while pos < end {
                let want = ((end - pos) as usize).min(64 * 1024);
                let page = pos & !4095;
                let map_end = pos + want as u64;
                let map = unsafe {
                    memmap2::MmapOptions::new()
                        .offset(page)
                        .len((map_end - page) as usize)
                        .map(file)?
                };
                let window = &map[(pos - page) as usize..];
                let n = window.len();
                let last = pos + n as u64 >= end;
                if last {
                    total += count_window_lines(&window[..n], &mut carry, matcher, true);
                    break;
                }
                match memchr::memrchr(b'\n', &window[..n]) {
                    Some(i) => {
                        if !carry.is_empty() {
                            carry.extend_from_slice(&window[..=i]);
                            total += count_buf(&carry, matcher);
                            carry.clear();
                        } else {
                            total += count_buf(&window[..=i], matcher);
                        }
                        pos += (i + 1) as u64;
                    }
                    None => {
                        carry.extend_from_slice(&window[..n]);
                        pos += n as u64;
                    }
                }
            }
            if !carry.is_empty() {
                total += count_buf(&carry, matcher);
            }
            Ok(total)
        })
    }
}

fn count_read_range(
    file: &std::fs::File,
    start: u64,
    end: u64,
    matcher: &Matcher,
) -> std::io::Result<u64> {
    if start >= end {
        return Ok(0);
    }
    COUNT_WINDOW.with(|slot| {
        let mut window = slot.borrow_mut();
        window.clear();
        if window.capacity() < PAR_COUNT_WINDOW {
            let need = PAR_COUNT_WINDOW - window.capacity();
            window.reserve(need);
        }
        COUNT_CARRY.with(|carry_slot| {
        let mut carry = carry_slot.borrow_mut();
        carry.clear();
        let mut pos = start;
        let mut total = 0u64;
        while pos < end {
            let want = ((end - pos) as usize).min(PAR_COUNT_WINDOW);
            if window.len() < want {
                window.resize(want, 0);
            }
            let n = crate::fileio::pread_fill(file, pos, &mut window[..want])?;
            if n == 0 {
                break;
            }
            let last = pos + n as u64 >= end;
            if last {
                total += count_window_lines(&window[..n], &mut carry, matcher, true);
                break;
            }
            match memchr::memrchr(b'\n', &window[..n]) {
                Some(i) => {
                    if !carry.is_empty() {
                        carry.extend_from_slice(&window[..=i]);
                        total += count_buf(&carry, matcher);
                        carry.clear();
                    } else {
                        total += count_buf(&window[..=i], matcher);
                    }
                    pos += (i + 1) as u64;
                }
                None => {
                    carry.extend_from_slice(&window[..n]);
                    pos += n as u64;
                }
            }
        }
        if !carry.is_empty() {
            total += count_buf(&carry, matcher);
        }
        Ok(total)
        })
    })
}

fn count_window_lines(window: &[u8], carry: &mut Vec<u8>, matcher: &Matcher, last: bool) -> u64 {
    if window.is_empty() {
        return 0;
    }
    if carry.is_empty() {
        let use_len = if last {
            window.len()
        } else {
            match memchr::memrchr(b'\n', window) {
                Some(i) => i + 1,
                None => 0,
            }
        };
        let mut total = 0u64;
        if use_len > 0 {
            total += count_buf(&window[..use_len], matcher);
        }
        if use_len < window.len() {
            carry.extend_from_slice(&window[use_len..]);
        }
        return total;
    }
    match memchr::memchr(b'\n', window) {
        Some(nl) => {
            carry.extend_from_slice(&window[..=nl]);
            let mut total = count_buf(carry, matcher);
            carry.clear();
            let rest = &window[nl + 1..];
            if rest.is_empty() {
                return total;
            }
            let use_len = if last {
                rest.len()
            } else {
                match memchr::memrchr(b'\n', rest) {
                    Some(i) => i + 1,
                    None => 0,
                }
            };
            if use_len > 0 {
                total += count_buf(&rest[..use_len], matcher);
            }
            if use_len < rest.len() {
                carry.extend_from_slice(&rest[use_len..]);
            }
            total
        }
        None => {
            carry.extend_from_slice(window);
            if last {
                let total = count_buf(carry, matcher);
                carry.clear();
                total
            } else {
                0
            }
        }
    }
}

pub fn count_buf_parallel(data: &[u8], matcher: &Matcher, threads: usize) -> SearchStats {
    if data.len() < 2 * 1024 * 1024 || threads <= 1 {
        return count_stats(data, matcher);
    }
    let mut bounds = Vec::with_capacity(threads + 1);
    bounds.push(0usize);
    for i in 1..threads {
        let mut at = data.len() * i / threads;
        if at < data.len() {
            if let Some(rel) = memchr::memchr(b'\n', &data[at..]) {
                at += rel + 1;
            } else {
                at = data.len();
            }
        }
        if at > *bounds.last().unwrap() && at < data.len() {
            bounds.push(at);
        }
    }
    bounds.push(data.len());
    bounds.dedup();

    let mut total = 0u64;
    std::thread::scope(|scope| {
        let mut joins = Vec::new();
        for pair in bounds.windows(2) {
            let chunk = &data[pair[0]..pair[1]];
            joins.push(scope.spawn(move || count_buf(chunk, matcher)));
        }
        for join in joins {
            total += join.join().unwrap_or(0);
        }
    });
    SearchStats {
        matched: total > 0,
        count: total,
    }
}

fn search_literal(
    data: &[u8],
    needle: &[u8],
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    if needle.is_empty() {
        return search_lines(
            data, &MatcherLiteralEmpty, mode, line_number, with_filename, path, first_line, out,
        );
    }
    let probe = crate::literal::make_lit_probe(needle);
    {
        let mut stats = SearchStats::default();
        let mut pos = 0usize;
        let mut line_no = first_line;
        let mut scanned = 0usize;
        while pos < data.len() {
            let at = crate::literal::find_lit(data, pos, needle, probe);
            if at >= data.len() {
                break;
            }
            let line_end = crate::simd::find_nl(data, at);
            stats.matched = true;
            stats.count += 1;
            match mode {
                Mode::Count => {}
                Mode::FilesWithMatches => return stats,
                Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
                    let line_start = match memchr::memrchr(b'\n', &data[..at]) {
                        Some(i) => i + 1,
                        None => 0,
                    };
                    if line_number {
                        line_no += count_nl(&data[scanned..line_start]);
                        scanned = line_start;
                    }
                    out.write_line(
                        with_filename,
                        path,
                        line_number,
                        line_no,
                        &data[line_start..line_end],
                    );
                }
            }
            pos = if line_end < data.len() {
                line_end + 1
            } else {
                data.len()
            };
        }
        stats
    }
}

fn search_literal_first(
    data: &[u8],
    needle: &[u8],
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut pos = 0usize;
    let mut line_no = first_line;
    let mut scanned = 0usize;
    let n = needle.len();
    while pos + n <= data.len() {
        let Some(rel) = memchr::memchr(needle[0], &data[pos..=data.len() - n]) else {
            break;
        };
        let at = pos + rel;
        if data[at + 1..at + n] != needle[1..] {
            pos = at + 1;
            continue;
        }
        let line_end = match memchr::memchr(b'\n', &data[at..]) {
            Some(i) => at + i,
            None => data.len(),
        };
        stats.matched = true;
        stats.count += 1;
        match mode {
            Mode::Count => {}
            Mode::FilesWithMatches => return stats,
            Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
                let line_start = match memchr::memrchr(b'\n', &data[..at]) {
                    Some(i) => i + 1,
                    None => 0,
                };
                if line_number {
                    line_no += count_nl(&data[scanned..line_start]);
                    scanned = line_start;
                }
                out.write_line(
                    with_filename,
                    path,
                    line_number,
                    line_no,
                    &data[line_start..line_end],
                );
            }
        }
        pos = if line_end < data.len() {
            line_end + 1
        } else {
            data.len()
        };
    }
    stats
}

fn search_regex(
    data: &[u8],
    re: &regex::bytes::Regex,
    prefilters: &[Vec<u8>],
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    if !prefilters.is_empty() {
        return search_regex_prefilter(
            data,
            re,
            prefilters,
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
        );
    }
    let mut stats = SearchStats::default();
    let mut next_allowed = 0usize;
    let mut line_no = first_line;
    let mut scanned = 0usize;
    for m in re.find_iter(data) {
        if m.start() < next_allowed {
            continue;
        }
        let line_end = match memchr::memchr(b'\n', &data[m.start()..]) {
            Some(i) => m.start() + i,
            None => data.len(),
        };
        stats.matched = true;
        stats.count += 1;
        match mode {
            Mode::Count => {}
            Mode::FilesWithMatches => return stats,
            Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
                let line_start = match memchr::memrchr(b'\n', &data[..m.start()]) {
                    Some(i) => i + 1,
                    None => 0,
                };
                if line_number {
                    line_no += count_nl(&data[scanned..line_start]);
                    scanned = line_start;
                }
                out.write_line(with_filename, path, line_number, line_no, &data[line_start..line_end]);
            }
        }
        next_allowed = if line_end < data.len() {
            line_end + 1
        } else {
            data.len()
        };
    }
    stats
}

fn count_literal(data: &[u8], needle: &[u8]) -> u64 {
    if needle.is_empty() {
        let mut lines = memchr::memchr_iter(b'\n', data).count() as u64;
        if data.last().copied() != Some(b'\n') {
            lines += 1;
        }
        return lines;
    }
    if COUNT_SIMD.with(|flag| flag.get()) {
        let probe = crate::literal::make_lit_probe(needle);
        let nlen = needle.len();
        let mut count = 0u64;
        let mut pos = 0usize;
        while pos < data.len() {
            let at = crate::literal::find_lit(data, pos, needle, probe);
            if at >= data.len() {
                break;
            }
            count += 1;
            let after = at + nlen;
            if after >= data.len() {
                break;
            }
            let nl = crate::simd::find_nl(data, after);
            if nl >= data.len() {
                break;
            }
            pos = nl + 1;
        }
        return count;
    }
    // Short literals are cheaper to confirm from the first byte than to run
    // through a substring finder on every candidate line.
    if needle.len() <= 16 {
        return count_literal_first(data, needle);
    }
    with_literal_finder(needle, |finder| {
        let mut count = 0u64;
        let mut pos = 0usize;
        while pos < data.len() {
            let Some(rel) = finder.find(&data[pos..]) else {
                break;
            };
            let at = pos + rel;
            count += 1;
            pos = match memchr::memchr(b'\n', &data[at..]) {
                Some(i) => at + i + 1,
                None => data.len(),
            };
        }
        count
    })
}

#[inline(always)]
fn count_literal_first(data: &[u8], needle: &[u8]) -> u64 {
    let n = needle.len();
    if data.len() < n {
        return 0;
    }
    let mut count = 0u64;
    let mut pos = 0usize;
    let last = data.len() - n;
    let tail = if n == 5 {
        Some(u32::from_le_bytes([needle[1], needle[2], needle[3], needle[4]]))
    } else {
        None
    };
    while pos <= last {
        let Some(rel) = memchr::memchr(needle[0], &data[pos..=last]) else {
            break;
        };
        let at = pos + rel;
        let matched = if let Some(tail) = tail {
            u32::from_le_bytes([data[at + 1], data[at + 2], data[at + 3], data[at + 4]]) == tail
        } else {
            data[at + 1..at + n] == needle[1..]
        };
        if matched {
            count += 1;
            pos = match memchr::memchr(b'\n', &data[at..]) {
                Some(i) => at + i + 1,
                None => data.len(),
            };
        } else {
            pos = at + 1;
        }
    }
    count
}

fn count_regex(data: &[u8], re: &regex::bytes::Regex, prefilters: &[Vec<u8>]) -> u64 {
    if !prefilters.is_empty() {
        let mut count = 0u64;
        let mut pos = 0usize;
        let mut cursor = PrefilterCursor::new(prefilters);
        while pos < data.len() {
            let Some(at) = cursor.next_at(data, pos) else {
                break;
            };
            let line_start = match memchr::memrchr(b'\n', &data[..at]) {
                Some(i) => i + 1,
                None => 0,
            };
            let line_end = match memchr::memchr(b'\n', &data[at..]) {
                Some(i) => at + i,
                None => data.len(),
            };
            if re.is_match(&data[line_start..line_end]) {
                count += 1;
            }
            pos = if line_end < data.len() {
                line_end + 1
            } else {
                data.len()
            };
        }
        return count;
    }
    let mut count = 0u64;
    let mut next_allowed = 0usize;
    for m in re.find_iter(data) {
        if m.start() < next_allowed {
            continue;
        }
        count += 1;
        next_allowed = match memchr::memchr(b'\n', &data[m.start()..]) {
            Some(i) => m.start() + i + 1,
            None => data.len(),
        };
    }
    count
}

fn search_regex_prefilter(
    data: &[u8],
    re: &regex::bytes::Regex,
    prefilters: &[Vec<u8>],
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut pos = 0usize;
    let mut line_no = first_line;
    let mut scanned = 0usize;
    let mut cursor = PrefilterCursor::new(prefilters);
    while pos < data.len() {
        let Some(at) = cursor.next_at(data, pos) else {
            break;
        };
        let line_start = match memchr::memrchr(b'\n', &data[..at]) {
            Some(i) => i + 1,
            None => 0,
        };
        let line_end = match memchr::memchr(b'\n', &data[at..]) {
            Some(i) => at + i,
            None => data.len(),
        };
        let line = &data[line_start..line_end];
        if re.is_match(line) {
            stats.matched = true;
            stats.count += 1;
            match mode {
                Mode::Count => {}
                Mode::FilesWithMatches => return stats,
                Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
                    if line_number {
                        line_no += count_nl(&data[scanned..line_start]);
                        scanned = line_start;
                    }
                    out.write_line(with_filename, path, line_number, line_no, line);
                }
            }
        }
        pos = if line_end < data.len() {
            line_end + 1
        } else {
            data.len()
        };
    }
    stats
}

enum PrefilterCursor {
    Memmem {
        next: Vec<Option<usize>>,
        filled: Vec<bool>,
    },
    Aho,
    None,
}

impl PrefilterCursor {
    fn new(prefilters: &[Vec<u8>]) -> Self {
        let nonempty = prefilters.iter().filter(|p| !p.is_empty()).count();
        if nonempty == 0 {
            return Self::None;
        }
        if nonempty <= MEMMEM_PREFILTER_LIMIT || !ensure_prefilter_ac(prefilters) {
            ensure_prefilter_finders(prefilters);
            return Self::Memmem {
                next: vec![None; nonempty],
                filled: vec![false; nonempty],
            };
        }
        Self::Aho
    }

    fn next_at(&mut self, data: &[u8], pos: usize) -> Option<usize> {
        match self {
            Self::None => None,
            Self::Aho => PREFILTER_AC.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .and_then(|(_, ac)| ac.find(&data[pos..]).map(|m| pos + m.start()))
            }),
            Self::Memmem { next, filled } => PREFILTER_FINDERS.with(|slot| {
                let slot = slot.borrow();
                let finders = &slot.as_ref()?.1;
                let mut best = None;
                for (i, finder) in finders.iter().enumerate() {
                    if !filled[i] || next[i].map(|at| at < pos).unwrap_or(false) {
                        next[i] = finder.find(&data[pos..]).map(|rel| pos + rel);
                        filled[i] = true;
                    }
                    if let Some(at) = next[i] {
                        best = Some(best.map(|b: usize| b.min(at)).unwrap_or(at));
                    }
                }
                best
            }),
        }
    }
}

fn ensure_prefilter_finders(prefilters: &[Vec<u8>]) {
    PREFILTER_FINDERS.with(|slot| {
        let mut slot = slot.borrow_mut();
        let rebuild = slot
            .as_ref()
            .map(|(cached, _)| cached.as_slice() != prefilters)
            .unwrap_or(true);
        if rebuild {
            let owned = prefilters.to_vec();
            let finders = owned
                .iter()
                .filter(|p| !p.is_empty())
                .map(|p| memchr::memmem::Finder::new(p).into_owned())
                .collect();
            *slot = Some((owned, finders));
        }
    });
}

fn ensure_prefilter_ac(prefilters: &[Vec<u8>]) -> bool {
    PREFILTER_AC.with(|slot| {
        let mut slot = slot.borrow_mut();
        let rebuild = slot
            .as_ref()
            .map(|(cached, _)| cached.as_slice() != prefilters)
            .unwrap_or(true);
        if rebuild {
            match aho_corasick::AhoCorasick::new(prefilters) {
                Ok(ac) => *slot = Some((prefilters.to_vec(), ac)),
                Err(_) => {
                    *slot = None;
                    return false;
                }
            }
        }
        slot.is_some()
    })
}

fn search_lines(
    data: &[u8],
    matcher: &dyn LineMatch,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut line_no = first_line;
    let mut start = 0usize;
    while start < data.len() {
        let rel = memchr::memchr(b'\n', &data[start..]);
        let end = match rel {
            Some(i) => start + i,
            None => data.len(),
        };
        let line = &data[start..end];
        if matcher.line_match(line) {
            stats.matched = true;
            stats.count += 1;
            match mode {
                Mode::Count => {}
                Mode::FilesWithMatches => return stats,
                Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
                    out.write_line(with_filename, path, line_number, line_no, line)
                }
            }
        }
        if rel.is_none() {
            break;
        }
        start = end + 1;
        line_no += 1;
    }
    stats
}

trait LineMatch {
    fn line_match(&self, line: &[u8]) -> bool;
}

impl LineMatch for Matcher {
    fn line_match(&self, line: &[u8]) -> bool {
        self.is_match(line)
    }
}

struct MatcherLiteralEmpty;

impl LineMatch for MatcherLiteralEmpty {
    fn line_match(&self, _line: &[u8]) -> bool {
        true
    }
}

fn count_nl(data: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', data).count() as u64
}

/// Search a large file in 256 KiB windows so the whole file is never mapped
/// or held in memory. Chunks end on a newline, so line-oriented matching
/// stays the same as a whole-buffer search.
pub fn search_path_stream(
    path: &std::path::Path,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    display: &str,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    if size < PREAD_COUNT_MIN {
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut &file, &mut data)?;
        return Ok(search_buf(
            &data, matcher, mode, line_number, with_filename, display, out,
        ));
    }
    if mode == Mode::Count {
        return count_path_parallel(path, matcher, 1);
    }
    let mut window = vec![0u8; PREAD_WINDOW];
    let mut carry = Vec::new();
    let mut pos = 0u64;
    let mut first_line = 1u64;
    let mut stats = SearchStats::default();
    while pos < size {
        let want = ((size - pos) as usize).min(PREAD_WINDOW);
        let n = crate::fileio::pread_fill(&file, pos, &mut window[..want])?;
        if n == 0 {
            break;
        }
        pos += n as u64;
        let last = pos >= size;
        let (chunk_owned, chunk_len) = take_complete_lines(&window[..n], &mut carry, last);
        let chunk = if let Some(owned) = chunk_owned.as_ref() {
            owned.as_slice()
        } else {
            &window[..chunk_len]
        };
        if chunk.is_empty() {
            continue;
        }
        let part = search_buf_from(
            chunk,
            matcher,
            mode,
            line_number,
            with_filename,
            display,
            first_line,
            out,
        );
        stats.matched |= part.matched;
        stats.count += part.count;
        first_line += count_nl(chunk);
        flush_stream(out)?;
        if mode == Mode::FilesWithMatches && stats.matched {
            return Ok(stats);
        }
    }
    if !carry.is_empty() {
        let part = search_buf_from(
            &carry,
            matcher,
            mode,
            line_number,
            with_filename,
            display,
            first_line,
            out,
        );
        stats.matched |= part.matched;
        stats.count += part.count;
        flush_stream(out)?;
    }
    Ok(stats)
}

fn flush_stream(out: &mut OutBuf) -> std::io::Result<()> {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    out.flush_to(&mut lock)
}

fn take_complete_lines(window: &[u8], carry: &mut Vec<u8>, last: bool) -> (Option<Vec<u8>>, usize) {
    if carry.is_empty() {
        let use_len = if last {
            window.len()
        } else {
            match memchr::memrchr(b'\n', window) {
                Some(i) => i + 1,
                None => 0,
            }
        };
        if use_len < window.len() {
            carry.extend_from_slice(&window[use_len..]);
        }
        return (None, use_len);
    }
    carry.extend_from_slice(window);
    let use_len = if last {
        carry.len()
    } else {
        match memchr::memrchr(b'\n', carry) {
            Some(i) => i + 1,
            None => 0,
        }
    };
    let chunk = carry[..use_len].to_vec();
    carry.drain(..use_len);
    let len = chunk.len();
    (Some(chunk), len)
}
