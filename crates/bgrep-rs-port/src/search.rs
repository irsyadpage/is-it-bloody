//! Search files the way Blood `bgrep` does: whole-buffer for small files,
//! 256 KiB streaming for larger walked files, and parallel `pread` counts
//! for files of 2 MiB or more.
//!
//! Literal search reuses a thread-local finder. Regex search can skip lines
//! that do not contain the prefilter extracted from the pattern.

use std::cell::RefCell;
use std::fs::File;

use crate::cli::Mode;
use crate::fileio::{
    file_size, looks_binary, pread_at, read_more, read_prefix, with_read_buf, CHUNK, HUGE,
    READ_BLOCK, WALKED_WHOLE_MAX,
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
    if data.is_empty() {
        return SearchStats::default();
    }
    if let Some(needle) = matcher.literal() {
        return search_literal(data, needle, mode, line_number, with_filename, path, out);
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
            out,
        );
    }
    search_lines(data, matcher, mode, line_number, with_filename, path, out)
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
    let size = file_size(file).unwrap_or(0);
    if size >= HUGE && mode == Mode::Count && threads > 1 {
        return count_file_parallel(file, size, matcher, threads.min(4));
    }
    let stream = if walked {
        size > WALKED_WHOLE_MAX
    } else {
        size >= HUGE
    };
    if stream {
        return search_stream(
            file,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        );
    }
    with_read_buf(|buf| {
        read_prefix(file, buf, READ_BLOCK)?;
        if buf.len() == READ_BLOCK {
            read_more(file, buf)?;
        }
        if looks_binary(buf) {
            return Ok(SearchStats::default());
        }
        Ok(search_buf(
            buf,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        ))
    })
}

fn search_stream(
    file: &mut File,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    with_read_buf(|buf| {
        let n = read_prefix(file, buf, READ_BLOCK)?;
        if n == 0 {
            return Ok(SearchStats::default());
        }
        if looks_binary(buf) {
            return Ok(SearchStats::default());
        }
        let mut stats = SearchStats::default();
        let mut line_no = 1u64;
        let mut carry = Vec::new();
        loop {
            let complete_end = match memchr::memrchr(b'\n', buf) {
                Some(i) => i + 1,
                None => 0,
            };
            if complete_end > 0 {
                consume_lines(
                    &buf[..complete_end],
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
                carry.clear();
                carry.extend_from_slice(&buf[complete_end..]);
            } else {
                carry.clear();
                carry.extend_from_slice(buf);
            }
            buf.clear();
            let got = read_prefix(file, buf, CHUNK)?;
            if got == 0 {
                break;
            }
            if !carry.is_empty() {
                let mut joined = carry.clone();
                joined.extend_from_slice(buf);
                *buf = joined;
                carry.clear();
            }
        }
        if !carry.is_empty() {
            consume_lines(
                &carry,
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

fn count_file_parallel(
    file: &File,
    size: u64,
    matcher: &Matcher,
    threads: usize,
) -> std::io::Result<SearchStats> {
    let threads = threads.max(1);
    let mut bounds = Vec::with_capacity(threads + 1);
    bounds.push(0u64);
    for i in 1..threads {
        bounds.push(size * i as u64 / threads as u64);
    }
    bounds.push(size);

    let mut total = 0u64;
    std::thread::scope(|scope| {
        let mut joins = Vec::new();
        for pair in bounds.windows(2) {
            let start = pair[0];
            let end = pair[1];
            joins.push(scope.spawn(move || count_pread_range(file, size, start, end, matcher)));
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

fn count_pread_range(
    file: &File,
    size: u64,
    start: u64,
    end: u64,
    matcher: &Matcher,
) -> std::io::Result<u64> {
    let mut from = start;
    if start > 0 {
        let mut probe = [0u8; 1];
        // Align to the next line so a match is not counted twice.
        let mut off = start;
        loop {
            if off >= size {
                return Ok(0);
            }
            let n = pread_at(file, off, &mut probe)?;
            if n == 0 {
                return Ok(0);
            }
            off += 1;
            if probe[0] == b'\n' {
                from = off;
                break;
            }
        }
    }
    let mut to = end;
    if end < size {
        let mut probe = [0u8; 1];
        let mut off = end;
        loop {
            if off >= size {
                to = size;
                break;
            }
            let n = pread_at(file, off, &mut probe)?;
            if n == 0 {
                to = size;
                break;
            }
            off += 1;
            if probe[0] == b'\n' {
                to = off;
                break;
            }
        }
    }
    if from >= to {
        return Ok(0);
    }
    let mut data = vec![0u8; (to - from) as usize];
    let mut filled = 0usize;
    while filled < data.len() {
        let n = pread_at(file, from + filled as u64, &mut data[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    data.truncate(filled);
    if looks_binary(&data[..data.len().min(READ_BLOCK)]) && from == 0 {
        return Ok(0);
    }
    let mut sink = OutBuf::new();
    Ok(search_buf(&data, matcher, Mode::Count, false, false, "", &mut sink).count)
}

#[allow(dead_code)]
pub fn count_buf_parallel(data: &[u8], matcher: &Matcher, threads: usize) -> SearchStats {
    if data.len() < 2 * 1024 * 1024 || threads <= 1 {
        let mut sink = OutBuf::new();
        return search_buf(data, matcher, Mode::Count, false, false, "", &mut sink);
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
            joins.push(scope.spawn(move || {
                let mut sink = OutBuf::new();
                search_buf(chunk, matcher, Mode::Count, false, false, "", &mut sink).count
            }));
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
    out: &mut OutBuf,
) -> SearchStats {
    if needle.is_empty() {
        return search_lines(data, &MatcherLiteralEmpty, mode, line_number, with_filename, path, out);
    }
    with_literal_finder(needle, |finder| {
        let mut stats = SearchStats::default();
        let mut pos = 0usize;
        let mut line_no = 1u64;
        let mut scanned = 0usize;
        while pos < data.len() {
            let Some(rel) = finder.find(&data[pos..]) else {
                break;
            };
            let at = pos + rel;
            let line_start = match memchr::memrchr(b'\n', &data[..at]) {
                Some(i) => i + 1,
                None => 0,
            };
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
    prefilters: &[Vec<u8>],
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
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
            out,
        );
    }
    let mut stats = SearchStats::default();
    let mut next_allowed = 0usize;
    let mut line_no = 1u64;
    let mut scanned = 0usize;
    for m in re.find_iter(data) {
        if m.start() < next_allowed {
            continue;
        }
        let line_start = match memchr::memrchr(b'\n', &data[..m.start()]) {
            Some(i) => i + 1,
            None => 0,
        };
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

fn search_regex_prefilter(
    data: &[u8],
    re: &regex::bytes::Regex,
    prefilters: &[Vec<u8>],
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut pos = 0usize;
    let mut line_no = 1u64;
    let mut scanned = 0usize;
    let finder = aho_corasick::AhoCorasick::new(prefilters).ok();
    while pos < data.len() {
        let at = if let Some(ac) = finder.as_ref() {
            match ac.find(&data[pos..]) {
                Some(m) => pos + m.start(),
                None => break,
            }
        } else {
            match find_prefilter(data, pos, prefilters) {
                Some(at) => at,
                None => break,
            }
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

fn find_prefilter(data: &[u8], pos: usize, prefilters: &[Vec<u8>]) -> Option<usize> {
    let mut best = None;
    for pref in prefilters {
        if pref.is_empty() {
            continue;
        }
        if let Some(rel) = memchr::memmem::find(&data[pos..], pref) {
            let at = pos + rel;
            best = Some(best.map(|b: usize| b.min(at)).unwrap_or(at));
        }
    }
    best
}

fn search_lines(
    data: &[u8],
    matcher: &dyn LineMatch,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut line_no = 1u64;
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

fn consume_lines(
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
    let mut start = 0usize;
    while start < data.len() {
        let rel = memchr::memchr(b'\n', &data[start..]);
        let end = match rel {
            Some(i) => start + i,
            None => data.len(),
        };
        let line = &data[start..end];
        if matcher.is_match(line) {
            stats.matched = true;
            stats.count += 1;
            match mode {
                Mode::Count => {}
                Mode::FilesWithMatches => return,
                Mode::Lines => out.write_line(with_filename, path, line_number, *line_no, line),
            }
        }
        if rel.is_none() {
            break;
        }
        start = end + 1;
        *line_no += 1;
    }
}

fn count_nl(data: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', data).count() as u64
}
