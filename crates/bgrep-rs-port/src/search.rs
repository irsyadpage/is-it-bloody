//! Search files the way Blood `bgrep` does: whole-buffer for small files,
//! 256 KiB streaming for larger walked files, serial 256 KiB streaming for
//! `-j 1` huge files, and parallel `pread` windows for files of 2 MiB or more.
//!
//! Literal search scans the needle with `memchr` (the Rust equivalent of
//! Blood's SIMD literal scan), then finds line bounds. For `-c`, CountSink
//! finds the needle and skips to the next newline without formatting lines.
//! Regex search scans required-literal prefilters first, then verifies
//! candidate lines.

use std::cell::RefCell;
use std::fs::File;

use crate::cli::Mode;
use crate::fileio::{
    last_line_end, load_opened, pread_fill, read_append, with_carry_buf, with_read_buf, LoadKind,
    CHUNK, HUGE, PAR_WINDOW,
};
use crate::matcher::Matcher;
use crate::output::OutBuf;

thread_local! {
    static FINDER: RefCell<Option<(Vec<u8>, memchr::memmem::Finder<'static>)>> =
        RefCell::new(None);
}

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
    search_buf_from(data, matcher, mode, line_number, with_filename, path, 1, out)
}

fn search_buf_from(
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
    if mode == Mode::Count || mode == Mode::FilesWithMatches {
        let count = count_block(data, matcher, mode == Mode::FilesWithMatches);
        return SearchStats {
            matched: count > 0,
            count,
        };
    }
    if let Some(needle) = matcher.literal() {
        return search_literal(
            data,
            needle,
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
        );
    }
    if let Some(re) = matcher.regex() {
        return search_regex(
            data,
            re,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
        );
    }
    search_lines(
        data,
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        first_line,
        out,
    )
}

pub fn search_file(
    file: &mut File,
    walked: bool,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    threads: usize,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    // Explicit `-c` keeps NUL as line content, matching Blood `huge_nul_skip`.
    let check_binary = walked || mode != Mode::Count;
    with_read_buf(|buf| {
        match load_opened(file, walked, check_binary, buf)? {
            LoadKind::Empty | LoadKind::Binary => Ok(SearchStats::default()),
            LoadKind::Whole => Ok(search_buf(
                buf,
                matcher,
                mode,
                line_number,
                with_filename,
                path,
                out,
            )),
            LoadKind::Huge { size } => {
                if size >= HUGE && mode == Mode::Count && threads > 1 {
                    count_file_parallel(file, size, matcher, threads)
                } else {
                    search_stream(
                        file,
                        buf,
                        matcher,
                        mode,
                        line_number,
                        with_filename,
                        path,
                        walked,
                        check_binary,
                        out,
                    )
                }
            }
        }
    })
}

fn search_stream(
    file: &mut File,
    prefix: &mut Vec<u8>,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    walked: bool,
    check_binary: bool,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    with_carry_buf(|carry| {
        carry.extend_from_slice(prefix);
        prefix.clear();
        let mut stats = SearchStats::default();
        let mut line_no = 1u64;
        loop {
            if check_binary && walked && looks_binary_chunk(carry) {
                return Ok(SearchStats::default());
            }
            let cut = last_line_end(carry);
            if cut > 0 {
                consume_part(
                    &carry[..cut],
                    matcher,
                    mode,
                    line_number,
                    with_filename,
                    path,
                    out,
                    &mut line_no,
                    &mut stats,
                );
                if mode == Mode::FilesWithMatches && stats.matched {
                    return Ok(stats);
                }
                carry.drain(..cut);
            }
            let got = read_append(file, carry, CHUNK)?;
            if got == 0 {
                break;
            }
        }
        if !carry.is_empty() {
            consume_part(
                carry,
                matcher,
                mode,
                line_number,
                with_filename,
                path,
                out,
                &mut line_no,
                &mut stats,
            );
        }
        Ok(stats)
    })
}

fn looks_binary_chunk(data: &[u8]) -> bool {
    memchr::memchr(0, data).is_some()
}

fn consume_part(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
    line_no: &mut u64,
    stats: &mut SearchStats,
) {
    let part = search_buf_from(
        data,
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        *line_no,
        out,
    );
    stats.matched |= part.matched;
    stats.count += part.count;
    if line_number {
        *line_no += count_nl(data);
    }
}

fn count_block(data: &[u8], matcher: &Matcher, first_only: bool) -> u64 {
    if data.is_empty() {
        return 0;
    }
    if let Some(needle) = matcher.literal() {
        return count_literal_lines(data, needle, first_only);
    }
    if matcher.regex().is_some() {
        return count_regex_lines(data, matcher, first_only);
    }
    count_slow_lines(data, matcher, first_only)
}

fn count_literal_lines(data: &[u8], needle: &[u8], first_only: bool) -> u64 {
    if needle.is_empty() {
        let n = count_lines(data);
        return if first_only { n.min(1) } else { n };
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
            if first_only {
                return 1;
            }
            let after = at + needle.len();
            if after >= data.len() {
                break;
            }
            match memchr::memchr(b'\n', &data[after..]) {
                Some(i) => pos = after + i + 1,
                None => break,
            }
        }
        count
    })
}

fn count_regex_lines(data: &[u8], matcher: &Matcher, first_only: bool) -> u64 {
    let re = matcher.regex().unwrap();
    if matcher.has_prefilter() {
        let mut count = 0u64;
        let mut pos = 0usize;
        while pos < data.len() {
            let Some(at) = matcher.find_prefilter(data, pos) else {
                break;
            };
            let line_start = line_begin(data, at);
            let line_end = match memchr::memchr(b'\n', &data[at..]) {
                Some(i) => at + i,
                None => data.len(),
            };
            if re.is_match(&data[line_start..line_end]) {
                count += 1;
                if first_only {
                    return 1;
                }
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
    let mut start = 0usize;
    while start < data.len() {
        let rel = memchr::memchr(b'\n', &data[start..]);
        let end = match rel {
            Some(i) => start + i,
            None => data.len(),
        };
        if re.is_match(&data[start..end]) {
            count += 1;
            if first_only {
                return 1;
            }
        }
        if rel.is_none() {
            break;
        }
        start = end + 1;
    }
    count
}

fn count_slow_lines(data: &[u8], matcher: &Matcher, first_only: bool) -> u64 {
    let mut count = 0u64;
    let mut start = 0usize;
    while start < data.len() {
        let rel = memchr::memchr(b'\n', &data[start..]);
        let end = match rel {
            Some(i) => start + i,
            None => data.len(),
        };
        if matcher.is_match(&data[start..end]) {
            count += 1;
            if first_only {
                return 1;
            }
        }
        if rel.is_none() {
            break;
        }
        start = end + 1;
    }
    count
}

fn count_file_parallel(
    file: &File,
    size: u64,
    matcher: &Matcher,
    threads: usize,
) -> std::io::Result<SearchStats> {
    let threads = threads.max(1);
    let ranges = split_line_ranges(file, size, threads)?;
    let mut total = 0u64;
    std::thread::scope(|scope| {
        let mut joins = Vec::new();
        for (start, end) in ranges {
            // Windows `seek_read` can share a file cursor, so each worker gets
            // its own handle. Unix `read_at` is already positional.
            let handle = file.try_clone();
            joins.push(scope.spawn(move || match handle {
                Ok(owned) => count_pread_range(&owned, start, end, matcher),
                Err(err) => Err(err),
            }));
        }
        for join in joins {
            total += join.join().unwrap_or(Ok(0)).unwrap_or(0);
        }
    });
    Ok(SearchStats {
        matched: total > 0,
        count: total,
    })
}

fn split_line_ranges(file: &File, size: u64, threads: usize) -> std::io::Result<Vec<(u64, u64)>> {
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

fn align_to_line(file: &File, target: u64, size: u64) -> std::io::Result<u64> {
    let mut probe = [0u8; 4096];
    let mut off = target;
    while off < size {
        let want = ((size - off) as usize).min(probe.len());
        let n = pread_fill(file, off, &mut probe[..want])?;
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

fn count_pread_range(
    file: &File,
    start: u64,
    end: u64,
    matcher: &Matcher,
) -> std::io::Result<u64> {
    if start >= end {
        return Ok(0);
    }
    let mut carry = Vec::with_capacity(PAR_WINDOW);
    let mut window = vec![0u8; PAR_WINDOW];
    let mut pos = start;
    let mut total = 0u64;
    while pos < end {
        let want = ((end - pos) as usize).min(PAR_WINDOW);
        let n = pread_fill(file, pos, &mut window[..want])?;
        if n == 0 {
            break;
        }
        carry.extend_from_slice(&window[..n]);
        pos += n as u64;
        let use_len = if pos < end {
            last_line_end(&carry)
        } else {
            carry.len()
        };
        if use_len == 0 {
            continue;
        }
        total += count_block(&carry[..use_len], matcher, false);
        carry.drain(..use_len);
    }
    if !carry.is_empty() {
        total += count_block(&carry, matcher, false);
    }
    Ok(total)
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
            data,
            &MatcherLiteralEmpty,
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
        );
    }
    with_literal_finder(needle, |finder| {
        let mut stats = SearchStats::default();
        let mut pos = 0usize;
        let mut line_no = first_line;
        let mut scanned = 0usize;
        while pos < data.len() {
            let Some(rel) = finder.find(&data[pos..]) else {
                break;
            };
            let at = pos + rel;
            let line_start = line_begin(data, at);
            let line_end = match memchr::memchr(b'\n', &data[at..]) {
                Some(i) => at + i,
                None => data.len(),
            };
            stats.matched = true;
            stats.count += 1;
            match mode {
                Mode::Count => {}
                Mode::FilesWithMatches => return stats,
                Mode::Lines => {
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
    })
}

fn search_regex(
    data: &[u8],
    re: &regex::bytes::Regex,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    if matcher.has_prefilter() {
        return search_regex_prefilter(
            data,
            re,
            matcher,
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
        let line_start = line_begin(data, m.start());
        let line_end = match memchr::memchr(b'\n', &data[m.start()..]) {
            Some(i) => m.start() + i,
            None => data.len(),
        };
        stats.matched = true;
        stats.count += 1;
        match mode {
            Mode::Count => {}
            Mode::FilesWithMatches => return stats,
            Mode::Lines => {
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
        next_allowed = if line_end < data.len() {
            line_end + 1
        } else {
            data.len()
        };
    }
    stats
}

fn search_regex_prefilter(
    data: &[u8],
    re: &regex::bytes::Regex,
    matcher: &Matcher,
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
    while pos < data.len() {
        let Some(at) = matcher.find_prefilter(data, pos) else {
            break;
        };
        let line_start = line_begin(data, at);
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
                Mode::Lines => {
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
                Mode::Lines => out.write_line(with_filename, path, line_number, line_no, line),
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

fn line_begin(data: &[u8], at: usize) -> usize {
    match memchr::memrchr(b'\n', &data[..at]) {
        Some(i) => i + 1,
        None => 0,
    }
}

fn count_nl(data: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', data).count() as u64
}

fn count_lines(data: &[u8]) -> u64 {
    if data.is_empty() {
        return 0;
    }
    let n = count_nl(data);
    if data[data.len() - 1] == b'\n' {
        n
    } else {
        n + 1
    }
}

#[allow(dead_code)]
pub fn count_buf_parallel(data: &[u8], matcher: &Matcher, threads: usize) -> SearchStats {
    let mut sink = OutBuf::new();
    let _ = threads;
    search_buf(data, matcher, Mode::Count, false, false, "", &mut sink)
}
