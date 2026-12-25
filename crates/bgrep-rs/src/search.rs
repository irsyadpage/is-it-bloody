//! Search one file buffer and write matching lines or counts.
//!
//! Literal search reuses a thread-local finder. Regex search can skip lines
//! that do not contain the prefilter extracted from the pattern.

use std::cell::RefCell;

use crate::cli::Mode;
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
                Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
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
            Mode::Lines | Mode::CountMatches | Mode::FilesWithoutMatch | Mode::Files => {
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
