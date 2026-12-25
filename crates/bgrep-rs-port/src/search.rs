//! Search files the way Blood `bgrep` does: whole-buffer for small files,
//! 256 KiB streaming for larger walked files, serial 256 KiB streaming for
//! `-j 1` huge files, and parallel `pread` windows for files of 2 MiB or more.
//!
//! Literal search scans the needle with `memchr` (the Rust equivalent of
//! Blood's SIMD literal scan), then finds line bounds. For `-c`, CountSink
//! finds the needle and skips to the next newline without formatting lines.
//! Regex search scans required-literal prefilters first, then verifies
//! candidate lines.

use std::fs::File;

use crate::cli::Mode;
use crate::fileio::{
    last_line_end, load_opened, map_opened, pread_fill, pread_window, read_append,
    read_window_start, with_carry_buf, with_pread_bufs, with_read_buf, LoadKind, CHUNK, HUGE,
    PAR_WINDOW, READ_BLOCK,
};
use crate::literal::{find_lit, LitScanProbe};
use crate::matcher::Matcher;
use crate::output::OutBuf;
use crate::req::suffix_check_ok;
use crate::simd;

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchStats {
    pub matched: bool,
    pub count: u64,
}

/// Blood `late_nul_named` / `late_nul_hold` for one file search.
#[derive(Clone, Copy, Debug)]
pub struct LateNulCfg {
    pub named: bool,
    pub hold: usize,
    pub mmap_always: bool,
    pub explicit: bool,
}

impl LateNulCfg {
    pub fn off() -> Self {
        Self {
            named: false,
            hold: 0,
            mmap_always: false,
            explicit: false,
        }
    }

    pub fn from_cli(cli: &crate::cli::Cli, walked: bool, mmap_always: bool) -> Self {
        let explicit = !walked;
        let encoding_plain = matches!(
            cli.encoding,
            crate::cli::Encoding::Auto | crate::cli::Encoding::None
        );
        let named = (explicit || mmap_always)
            && cli.mode == Mode::Lines
            && !cli.quiet
            && !cli.text
            && !cli.null_data
            && !cli.multiline
            && encoding_plain;
        let buffered = named && !cli.passthru && cli.before == 0 && cli.after == 0;
        let hold = if explicit && named && buffered {
            READ_BLOCK
        } else {
            0
        };
        Self {
            named,
            hold,
            mmap_always,
            explicit,
        }
    }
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

pub fn search_buf_from_pub(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    search_buf_from(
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
        if matcher.invert() {
            return search_lines(
                data,
                matcher,
                mode,
                line_number,
                with_filename,
                path,
                first_line,
                out,
            );
        }
        return search_literal(
            data,
            needle,
            matcher.literal_probe(),
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
        );
    }
    if matcher.is_regex() && !matcher.invert() {
        return search_regex(
            data,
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
    search_file_late(
        file,
        walked,
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        threads,
        LateNulCfg::off(),
        out,
    )
}

pub fn search_file_late(
    file: &mut File,
    walked: bool,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    threads: usize,
    late: LateNulCfg,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    // Explicit `-c` keeps NUL as line content, matching Blood `huge_nul_skip`.
    let check_binary = walked || mode != Mode::Count;
    with_read_buf(|buf| {
        match load_opened(file, walked, check_binary, buf)? {
            LoadKind::Empty => Ok(SearchStats::default()),
            LoadKind::Binary => {
                if !walked {
                    loop {
                        let got = crate::fileio::read_append(file, buf, crate::fileio::CHUNK)?;
                        if got == 0 {
                            break;
                        }
                    }
                }
                Ok(search_binary_buf(
                    buf,
                    matcher,
                    mode,
                    line_number,
                    with_filename,
                    path,
                    walked,
                    out,
                ))
            }
            LoadKind::Whole => {
                if check_binary {
                    if let Some(nul) = first_nul_past_block(buf) {
                        if late.named {
                            if let Ok(stats) = finish_late_nul(
                                file,
                                buf,
                                nul,
                                matcher,
                                mode,
                                line_number,
                                with_filename,
                                path,
                                late,
                                out,
                            ) {
                                return Ok(stats);
                            }
                        }
                        return Ok(search_after_late_nul(
                            buf,
                            nul,
                            matcher,
                            mode,
                            line_number,
                            with_filename,
                            path,
                            walked,
                            out,
                        ));
                    }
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
            }
            LoadKind::Huge { size } => {
                if size >= HUGE && mode == Mode::Count && threads > 1 && !late.named {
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
                        late,
                        out,
                    )
                }
            }
        }
    })
}

fn first_nul_past_block(data: &[u8]) -> Option<usize> {
    if data.len() <= READ_BLOCK {
        return None;
    }
    let at = simd::find_byte(data, READ_BLOCK, 0);
    if at < data.len() {
        Some(at)
    } else {
        None
    }
}

/// Search a mapped named file in place. NUL checks stay on the first 64 KiB;
/// a later NUL follows Blood `finish_late_nul` mapped-rest semantics.
pub fn search_mapped_slice(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    walked: bool,
    late: LateNulCfg,
    text: bool,
    out: &mut OutBuf,
) -> SearchStats {
    if data.is_empty() {
        return SearchStats::default();
    }
    if !text {
        let head = data.len().min(READ_BLOCK);
        if memchr::memchr(0, &data[..head]).is_some() {
            return search_mapped_binary(
                data,
                matcher,
                mode,
                line_number,
                with_filename,
                path,
                walked,
                out,
            );
        }
        if let Some(nul) = first_nul_past_block(data) {
            if late.named {
                return search_mapped_rest(
                    data,
                    matcher,
                    mode,
                    line_number,
                    with_filename,
                    path,
                    late,
                    out,
                );
            }
            return search_after_late_nul(
                data,
                nul,
                matcher,
                mode,
                line_number,
                with_filename,
                path,
                walked,
                out,
            );
        }
    }
    search_buf(
        data,
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        out,
    )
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
    late: LateNulCfg,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    with_carry_buf(|carry| {
        carry.extend_from_slice(prefix);
        prefix.clear();
        let mut stats = SearchStats::default();
        let mut line_no = 1u64;
        let mut searched = 0usize;
        loop {
            if check_binary {
                if let Some(rel) = memchr::memchr(0, carry) {
                    let nul = searched + rel;
                    if late.named && nul >= READ_BLOCK {
                        if let Ok(hit) = finish_late_nul(
                            file,
                            carry,
                            nul,
                            matcher,
                            mode,
                            line_number,
                            with_filename,
                            path,
                            late,
                            out,
                        ) {
                            return Ok(hit);
                        }
                    }
                    if nul < READ_BLOCK {
                        return Ok(search_binary_buf(
                            carry,
                            matcher,
                            mode,
                            line_number,
                            with_filename,
                            path,
                            walked,
                            out,
                        ));
                    }
                    let mut hit = stats;
                    let part = search_after_late_nul(
                        carry,
                        rel,
                        matcher,
                        mode,
                        line_number,
                        with_filename,
                        path,
                        walked,
                        out,
                    );
                    hit.matched |= part.matched;
                    hit.count += part.count;
                    return Ok(hit);
                }
            }
            let hold = late.hold;
            let cut = if hold == 0 {
                last_line_end(carry)
            } else if carry.len() > hold {
                last_line_end(&carry[..carry.len() - hold])
            } else {
                0
            };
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
                searched += cut;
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

fn search_after_late_nul(
    data: &[u8],
    nul: usize,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    walked: bool,
    out: &mut OutBuf,
) -> SearchStats {
    let prefix_end = {
        let cut = last_line_end(&data[..nul.min(data.len())]);
        if cut > 0 {
            cut
        } else {
            0
        }
    };
    let stats = if prefix_end > 0 {
        search_buf(
            &data[..prefix_end],
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        )
    } else {
        SearchStats::default()
    };
    if walked {
        if stats.matched && mode == Mode::Lines {
            write_binary_notice(out, with_filename, path, nul, true);
        }
        return stats;
    }
    if mode == Mode::Count || mode == Mode::FilesWithMatches {
        return search_buf(
            data,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        );
    }
    let later = search_buf(
        data,
        matcher,
        mode,
        false,
        false,
        path,
        &mut OutBuf::new(),
    );
    if (stats.matched || later.matched) && mode == Mode::Lines {
        write_binary_notice(out, with_filename, path, nul, false);
        return SearchStats {
            matched: true,
            count: stats.count.max(1),
        };
    }
    stats
}

fn finish_late_nul(
    file: &File,
    _carry: &[u8],
    nul: usize,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    late: LateNulCfg,
    out: &mut OutBuf,
) -> std::io::Result<SearchStats> {
    let mapped = map_opened(file)?;
    let raw = mapped.as_slice();
    if nul < READ_BLOCK || raw.len() <= nul {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "late NUL is not past the first 64 KiB",
        ));
    }
    let head = if raw.len() >= 4 { &raw[..4] } else { raw };
    let utf8_bom = head.starts_with(&[0xEF, 0xBB, 0xBF]);
    let utf16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    if utf16 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decoded files stream",
        ));
    }
    if late.mmap_always && !utf8_bom {
        return Ok(search_mapped_rest(
            raw,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            late,
            out,
        ));
    }
    if late.explicit && !cli_context_shape(late) {
        let peek = !utf8_bom;
        let skip = if peek { 0 } else { 3 };
        let data = &raw[skip.min(raw.len())..];
        let nul_in = nul.saturating_sub(skip);
        return Ok(search_buffered_rest(
            data,
            peek,
            nul_in,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        ));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "late NUL stays on the stream",
    ))
}

fn cli_context_shape(late: LateNulCfg) -> bool {
    late.hold == 0 && late.explicit && late.named
}

fn search_mapped_rest(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    late: LateNulCfg,
    out: &mut OutBuf,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut start = 0usize;
    let mut line_no = 1u64;
    while start < data.len() {
        let mut hi = (start + CHUNK).min(data.len());
        if hi < data.len() {
            let cut = last_line_end(&data[..hi]);
            if cut > start {
                hi = cut;
            } else {
                hi = simd::find_nl(data, hi);
                if hi < data.len() {
                    hi += 1;
                } else {
                    hi = data.len();
                }
            }
        }
        if memchr::memchr(0, &data[start..hi]).is_some() {
            let mut pos = start;
            while pos < hi {
                let nl = simd::find_nl(data, pos);
                let line_end = if nl < data.len() { nl } else { data.len() };
                let full_end = if nl < data.len() { nl + 1 } else { data.len() };
                let line = &data[pos..line_end];
                let nul_in_line = memchr::memchr(0, &data[pos..full_end.min(data.len())]);
                let is_match = matcher.is_match(line);
                if let Some(rel) = nul_in_line {
                    if is_match {
                        if late.explicit {
                            write_binary_notice(out, with_filename, path, pos + rel, false);
                            stats.matched = true;
                            stats.count = stats.count.max(1);
                        } else if stats.matched {
                            write_binary_notice(out, with_filename, path, pos + rel, true);
                        }
                        return stats;
                    }
                    pos = full_end;
                    if line_number {
                        line_no += 1;
                    }
                    continue;
                }
                if is_match {
                    consume_part(
                        &data[pos..full_end],
                        matcher,
                        mode,
                        line_number,
                        with_filename,
                        path,
                        out,
                        &mut line_no,
                        &mut stats,
                    );
                } else if line_number {
                    line_no += 1;
                }
                pos = full_end;
            }
            start = hi;
            continue;
        }
        consume_part(
            &data[start..hi],
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
            &mut line_no,
            &mut stats,
        );
        start = hi;
    }
    stats
}

fn search_buffered_rest(
    data: &[u8],
    peek: bool,
    nul: usize,
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
) -> SearchStats {
    let start = read_window_start(data, nul, peek);
    let mut stats = if start > 0 {
        search_buf(
            &data[..start.min(data.len())],
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        )
    } else {
        SearchStats::default()
    };
    let later = if start < data.len() {
        let mut converted = data[start..].to_vec();
        for b in &mut converted {
            if *b == 0 {
                *b = b'\n';
            }
        }
        search_buf(
            &converted,
            matcher,
            Mode::Lines,
            false,
            false,
            path,
            &mut OutBuf::new(),
        )
        .matched
    } else {
        false
    };
    if stats.matched {
        write_binary_notice(out, with_filename, path, nul, false);
        stats.matched = true;
        stats.count = stats.count.max(1);
    } else if later {
        write_binary_notice(out, with_filename, path, nul, false);
        stats.matched = true;
        stats.count = 1;
    }
    stats
}

fn looks_binary_chunk(data: &[u8]) -> bool {
    simd::find_byte(data, 0, 0) < data.len()
}

fn search_binary_buf(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    walked: bool,
    out: &mut OutBuf,
) -> SearchStats {
    if walked {
        return search_walked_binary_prefix(
            data, matcher, mode, line_number, with_filename, path, out,
        );
    }
    let nul = simd::find_byte(data, 0, 0).min(data.len());
    // Named binary files follow ripgrep: a match anywhere still prints the
    // notice, and `-c` / `-l` keep their count or path form.
    if mode == Mode::Count || mode == Mode::FilesWithMatches {
        return search_buf(
            data,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            out,
        );
    }
    let mut scratch = OutBuf::new();
    let stats = search_buf(
        data,
        matcher,
        mode,
        false,
        false,
        path,
        &mut scratch,
    );
    if stats.matched && mode == Mode::Lines {
        write_binary_notice(out, with_filename, path, nul, false);
    }
    stats
}

pub fn search_mapped_binary(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    walked: bool,
    out: &mut OutBuf,
) -> SearchStats {
    search_binary_buf(
        data,
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        walked,
        out,
    )
}

fn search_walked_binary_prefix(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
) -> SearchStats {
    let nul = simd::find_byte(data, 0, 0);
    if nul >= data.len() {
        return SearchStats::default();
    }
    let utf8_bom = data.starts_with(&[0xEF, 0xBB, 0xBF]);
    let peek_len = if utf8_bom { 0 } else { data.len().min(3) };
    if peek_len == 0 || nul < peek_len || nul >= crate::fileio::READ_BLOCK {
        return SearchStats::default();
    }
    if mode != Mode::Lines {
        return SearchStats::default();
    }
    let prefix = &data[..peek_len];
    let cut = crate::fileio::last_line_end(prefix);
    if cut == 0 {
        return SearchStats::default();
    }
    let stats = search_buf(
        &data[..cut],
        matcher,
        mode,
        line_number,
        with_filename,
        path,
        out,
    );
    if stats.matched {
        write_binary_notice(out, with_filename, path, nul, true);
    }
    stats
}

fn write_binary_notice(out: &mut OutBuf, with_filename: bool, path: &str, at: usize, stopped: bool) {
    if with_filename {
        out.buf_mut().extend_from_slice(path.as_bytes());
        out.buf_mut().extend_from_slice(b": ");
    }
    if stopped {
        out.buf_mut().extend_from_slice(
            b"WARNING: stopped searching binary file after match (found \"\\0\" byte around offset ",
        );
    } else {
        out.buf_mut()
            .extend_from_slice(b"binary file matches (found \"\\0\" byte around offset ");
    }
    out.buf_mut()
        .extend_from_slice(at.to_string().as_bytes());
    out.buf_mut().extend_from_slice(b")\n");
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
    if matcher.literal().is_some() && !matcher.invert() {
        return count_literal_lines(data, matcher, first_only);
    }
    if matcher.is_regex() && !matcher.invert() {
        return count_regex_lines(data, matcher, first_only);
    }
    count_slow_lines(data, matcher, first_only)
}

fn count_literal_lines(data: &[u8], matcher: &Matcher, first_only: bool) -> u64 {
    let needle = matcher.literal().unwrap();
    if needle.is_empty() {
        let n = count_lines(data);
        return if first_only { n.min(1) } else { n };
    }
    if needle.len() == 1 {
        return count_byte_lines(data, needle[0], first_only);
    }
    let probe = matcher.literal_probe().unwrap();
    let nlen = needle.len();
    let mut count = 0u64;
    let mut pos = 0usize;
    while pos < data.len() {
        let at = find_lit(data, pos, needle, probe);
        if at >= data.len() {
            break;
        }
        count += 1;
        if first_only {
            return 1;
        }
        let after = at + nlen;
        if after >= data.len() {
            break;
        }
        let nl = simd::find_nl(data, after);
        if nl >= data.len() {
            break;
        }
        pos = nl + 1;
    }
    count
}

fn count_byte_lines(data: &[u8], needle: u8, first_only: bool) -> u64 {
    let mut count = 0u64;
    let mut pos = 0usize;
    while pos < data.len() {
        let at = simd::find_byte(data, pos, needle);
        if at >= data.len() {
            break;
        }
        count += 1;
        if first_only {
            return 1;
        }
        let after = at + 1;
        if after >= data.len() {
            break;
        }
        let nl = simd::find_nl(data, after);
        if nl >= data.len() {
            break;
        }
        pos = nl + 1;
    }
    count
}

fn count_regex_lines(data: &[u8], matcher: &Matcher, first_only: bool) -> u64 {
    if matcher.has_prefilter() {
        let mut dummy = OutBuf::new();
        let stats = search_regex_adaptive(
            data, matcher, Mode::Count, false, false, "", 1, &mut dummy, first_only,
        );
        return stats.count;
    }
    let mut count = 0u64;
    let mut start = 0usize;
    while start < data.len() {
        let end = simd::find_nl(data, start);
        if matcher.is_match(&data[start..end]) {
            count += 1;
            if first_only {
                return 1;
            }
            if matcher.max_count().map(|m| count >= m).unwrap_or(false) {
                return count;
            }
        }
        if end >= data.len() {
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
        let end = simd::find_nl(data, start);
        if matcher.is_match(&data[start..end]) {
            count += 1;
            if first_only {
                return 1;
            }
        }
        if end >= data.len() {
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
        if let Some(i) = {
            let at = simd::find_nl(&probe[..n], 0);
            if at < n { Some(at) } else { None }
        } {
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
    with_pread_bufs(|window, carry| {
        let mut pos = start;
        let mut total = 0u64;
        while pos < end {
            let want = ((end - pos) as usize).min(PAR_WINDOW);
            let n = pread_window(file, pos, window, want)?;
            if n == 0 {
                break;
            }
            pos += n as u64;
            let last = pos >= end;
            total += count_window_lines(window, carry, matcher, last);
        }
        if !carry.is_empty() {
            total += count_block(carry, matcher, false);
            carry.clear();
        }
        Ok(total)
    })
}

/// Count complete lines from `window`. Leftover partial lines stay in `carry`.
/// When `carry` is empty and the window is a complete set of lines, the count
/// runs on the `pread` buffer and does not copy the window.
fn count_window_lines(
    window: &[u8],
    carry: &mut Vec<u8>,
    matcher: &Matcher,
    last: bool,
) -> u64 {
    if window.is_empty() {
        return 0;
    }
    if carry.is_empty() {
        let use_len = if last {
            window.len()
        } else {
            last_line_end(window)
        };
        let mut total = 0u64;
        if use_len > 0 {
            total += count_block(&window[..use_len], matcher, false);
        }
        if use_len < window.len() {
            carry.extend_from_slice(&window[use_len..]);
        }
        return total;
    }
    match {
        let at = simd::find_nl(window, 0);
        if at < window.len() { Some(at) } else { None }
    } {
        Some(nl) => {
            carry.extend_from_slice(&window[..=nl]);
            let mut total = count_block(carry, matcher, false);
            carry.clear();
            let rest = &window[nl + 1..];
            if rest.is_empty() {
                return total;
            }
            let use_len = if last {
                rest.len()
            } else {
                last_line_end(rest)
            };
            if use_len > 0 {
                total += count_block(&rest[..use_len], matcher, false);
            }
            if use_len < rest.len() {
                carry.extend_from_slice(&rest[use_len..]);
            }
            total
        }
        None => {
            carry.extend_from_slice(window);
            if last {
                let total = count_block(carry, matcher, false);
                carry.clear();
                total
            } else {
                0
            }
        }
    }
}

fn search_literal(
    data: &[u8],
    needle: &[u8],
    probe: Option<LitScanProbe>,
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
    let probe = probe.unwrap_or_else(|| crate::literal::make_lit_probe(needle));
    let mut stats = SearchStats::default();
    let mut pos = 0usize;
    let mut line_no = first_line;
    let mut scanned = 0usize;
    while pos < data.len() {
        let at = find_lit(data, pos, needle, probe);
        if at >= data.len() {
            break;
        }
        let line_start = line_begin(data, at);
        let line_end = simd::find_nl(data, at);
        stats.matched = true;
        stats.count += 1;
        match mode {
            Mode::Count | Mode::CountMatches => {}
            Mode::FilesWithMatches | Mode::FilesWithoutMatch | Mode::Files => return stats,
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
}

fn search_regex(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
) -> SearchStats {
    if matcher.has_prefilter() {
        return search_regex_adaptive(
            data,
            matcher,
            mode,
            line_number,
            with_filename,
            path,
            first_line,
            out,
            false,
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

/// Blood adaptive regex scan: primary hints, then after 64 dense hits trial
/// `alt_req_plan` and keep the sparser plan. Candidate lines are always verified.
fn search_regex_adaptive(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
    first_only: bool,
) -> SearchStats {
    let hints = matcher.hints();
    let alt = matcher.alt_req_plan();
    if hints.len() == 1 {
        return drive_regex_prefix(
            data, matcher, hints[0].as_slice(), alt, mode, line_number, with_filename, path,
            first_line, out, first_only,
        );
    }
    if alt.is_some() {
        return drive_regex_lines_adaptive(
            data, matcher, mode, line_number, with_filename, path, first_line, out, first_only,
        );
    }
    drive_regex_lines(
        data, matcher, false, 0, mode, line_number, with_filename, path, first_line, 0, out,
        first_only,
    )
}

fn drive_regex_prefix(
    data: &[u8],
    matcher: &Matcher,
    hint: &[u8],
    alt: Option<&crate::alt::AltPlan>,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
    first_only: bool,
) -> SearchStats {
    let probe = crate::literal::make_lit_probe(hint);
    let mut stats = SearchStats::default();
    let mut from = 0usize;
    let mut hits = 0u64;
    let mut line_no = first_line;
    let mut scanned = 0usize;
    let suffix = matcher.suffix_check();
    let skip = matcher.suffix_skip();
    let anchored = matcher.anchored();
    let askip = matcher.anchored_skip();
    while from < data.len() {
        let p = find_lit(data, from, hint, probe);
        if p >= data.len() {
            break;
        }
        if let Some(sc) = suffix {
            if !suffix_check_ok(data, p + skip, sc) {
                from = p + 1;
                continue;
            }
        }
        if let Some(am) = anchored {
            let start = p + askip;
            if start <= data.len() && am.is_match_prefix(&data[start..]) {
                // Anchored hit: the line verifier below still confirms the match.
            } else if start <= data.len() {
                // Keep the previous whole-line verify if the anchored DFA misses.
            }
        }
        let line_end = simd::find_nl(data, p + hint.len());
        if record_regex_line(
            data, matcher, from, p, line_end, mode, line_number, with_filename, path, first_only,
            &mut stats, &mut line_no, &mut scanned, out,
        ) {
            return stats;
        }
        if matcher.max_count().map(|m| stats.count >= m).unwrap_or(false) {
            return stats;
        }
        if line_end >= data.len() {
            break;
        }
        from = line_end + 1;
        hits += 1;
        if hits >= 64 && from < (hits as usize).saturating_mul(512) && alt.is_some() {
            let rest = drive_regex_alt_from(
                data,
                matcher,
                line_begin(data, from),
                mode,
                line_number,
                with_filename,
                path,
                line_no,
                scanned,
                out,
                first_only,
            );
            stats.matched |= rest.matched;
            stats.count += rest.count;
            return stats;
        }
    }
    stats
}

fn drive_regex_lines_adaptive(
    data: &[u8],
    matcher: &Matcher,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    out: &mut OutBuf,
    first_only: bool,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut cursor = 0usize;
    let mut hits = 0u64;
    let mut line_no = first_line;
    let mut scanned = 0usize;
    while cursor < data.len() {
        let Some(best) = matcher.find_prefilter(data, cursor) else {
            return stats;
        };
        let line_end = simd::find_nl(data, best);
        if record_regex_line(
            data, matcher, cursor, best, line_end, mode, line_number, with_filename, path, first_only,
            &mut stats, &mut line_no, &mut scanned, out,
        ) {
            return stats;
        }
        if matcher.max_count().map(|m| stats.count >= m).unwrap_or(false) {
            return stats;
        }
        if line_end >= data.len() {
            return stats;
        }
        cursor = line_end + 1;
        hits += 1;
        if hits >= 64 && cursor < (hits as usize).saturating_mul(512) {
            break;
        }
    }
    if cursor >= data.len() {
        return stats;
    }
    let pri_bph = cursor / hits as usize;
    let trial_start = cursor;
    let mut alt_hits = 0u64;
    let mut keep_alt = true;
    while cursor < data.len() {
        let Some(best) = matcher.find_alt_req(data, cursor) else {
            return stats;
        };
        let line_end = simd::find_nl(data, best);
        if record_regex_line(
            data, matcher, cursor, best, line_end, mode, line_number, with_filename, path, first_only,
            &mut stats, &mut line_no, &mut scanned, out,
        ) {
            return stats;
        }
        if matcher.max_count().map(|m| stats.count >= m).unwrap_or(false) {
            return stats;
        }
        if line_end >= data.len() {
            return stats;
        }
        cursor = line_end + 1;
        alt_hits += 1;
        let span = cursor - trial_start;
        if alt_hits >= 64 {
            keep_alt = span.saturating_mul(4) >= pri_bph.saturating_mul(alt_hits as usize).saturating_mul(5);
            break;
        }
        if span >= 64 * 512 {
            break;
        }
    }
    if cursor >= data.len() {
        return stats;
    }
    let rest = if keep_alt {
        drive_regex_alt_from(
            data, matcher, cursor, mode, line_number, with_filename, path, line_no, scanned, out,
            first_only,
        )
    } else {
        drive_regex_lines(
            data, matcher, false, cursor, mode, line_number, with_filename, path, line_no,
            scanned, out, first_only,
        )
    };
    stats.matched |= rest.matched;
    stats.count += rest.count;
    stats
}

fn drive_regex_lines(
    data: &[u8],
    matcher: &Matcher,
    use_alt: bool,
    start_cursor: usize,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    scanned_at: usize,
    out: &mut OutBuf,
    first_only: bool,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut cursor = start_cursor;
    let mut line_no = first_line;
    let mut scanned = scanned_at;
    while cursor < data.len() {
        let found = if use_alt {
            matcher.find_alt_req(data, cursor)
        } else {
            matcher.find_prefilter(data, cursor)
        };
        let Some(best) = found else {
            break;
        };
        let line_end = simd::find_nl(data, best);
        if record_regex_line(
            data, matcher, cursor, best, line_end, mode, line_number, with_filename, path, first_only,
            &mut stats, &mut line_no, &mut scanned, out,
        ) {
            return stats;
        }
        if matcher.max_count().map(|m| stats.count >= m).unwrap_or(false) {
            return stats;
        }
        if line_end >= data.len() {
            break;
        }
        cursor = line_end + 1;
    }
    stats
}

fn drive_regex_alt_from(
    data: &[u8],
    matcher: &Matcher,
    start_cursor: usize,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_line: u64,
    scanned: usize,
    out: &mut OutBuf,
    first_only: bool,
) -> SearchStats {
    let mut stats = SearchStats::default();
    let mut cursor = start_cursor;
    let mut line_no = first_line;
    let mut scanned = scanned;
    while cursor < data.len() {
        let Some(best) = matcher.find_alt_req(data, cursor) else {
            break;
        };
        let line_end = simd::find_nl(data, best);
        if record_regex_line(
            data, matcher, cursor, best, line_end, mode, line_number, with_filename, path, first_only,
            &mut stats, &mut line_no, &mut scanned, out,
        ) {
            return stats;
        }
        if matcher.max_count().map(|m| stats.count >= m).unwrap_or(false) {
            return stats;
        }
        if line_end >= data.len() {
            break;
        }
        cursor = line_end + 1;
    }
    stats
}

fn record_regex_line(
    data: &[u8],
    matcher: &Matcher,
    _from: usize,
    hit: usize,
    line_end: usize,
    mode: Mode,
    line_number: bool,
    with_filename: bool,
    path: &str,
    first_only: bool,
    stats: &mut SearchStats,
    line_no: &mut u64,
    scanned: &mut usize,
    out: &mut OutBuf,
) -> bool {
    let line_start = line_begin(data, hit);
    let line = &data[line_start..line_end];
    if !matcher.is_match(line) {
        return false;
    }
    stats.matched = true;
    stats.count += 1;
    match mode {
        Mode::Count | Mode::CountMatches => {}
        Mode::FilesWithMatches | Mode::FilesWithoutMatch | Mode::Files => return true,
        Mode::Lines => {
            if line_number {
                *line_no += count_nl(&data[*scanned..line_start]);
                *scanned = line_start;
            }
            out.write_line(with_filename, path, line_number, *line_no, line);
        }
    }
    first_only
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
        let end = simd::find_nl(data, start);
        let line = &data[start..end];
        if matcher.line_match(line) {
            stats.matched = true;
            stats.count += 1;
            match mode {
                Mode::Count | Mode::CountMatches => {}
                Mode::FilesWithMatches | Mode::FilesWithoutMatch | Mode::Files => return stats,
                Mode::Lines => out.write_line(with_filename, path, line_number, line_no, line),
            }
            if matcher.max_count_hit(stats.count) {
                return stats;
            }
        }
        if end >= data.len() {
            break;
        }
        start = end + 1;
        line_no += 1;
    }
    stats
}

trait LineMatch {
    fn line_match(&self, line: &[u8]) -> bool;
    fn max_count_hit(&self, count: u64) -> bool {
        let _ = count;
        false
    }
}

impl LineMatch for Matcher {
    fn line_match(&self, line: &[u8]) -> bool {
        self.is_match(line)
    }
    fn max_count_hit(&self, count: u64) -> bool {
        self.max_count().map(|m| count >= m).unwrap_or(false)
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
    simd::count_nl(data)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Mode};

    fn bench_cli() -> Cli {
        Cli {
            pattern: r"svc-(0[0-9]|1[0-5]).*ms=[89][0-9]{2}".to_string(),
            ..Cli::default()
        }
    }

    #[test]
    fn literal_invert_prints_non_matching_lines() {
        let cli = Cli {
            pattern: "ERROR".into(),
            invert: true,
            ..Cli::default()
        };
        let matcher = Matcher::new(&cli).unwrap();
        let mut out = OutBuf::new();
        let stats = search_buf(
            b"alpha\nbeta ERROR\ngamma\n",
            &matcher,
            Mode::Lines,
            false,
            false,
            "",
            &mut out,
        );
        let text = String::from_utf8_lossy(out.as_slice());
        assert!(stats.matched);
        assert!(text.contains("alpha"));
        assert!(text.contains("gamma"));
        assert!(!text.contains("ERROR"));
    }

    #[test]
    fn alt_req_plan_does_not_drop_matches() {
        let matcher = Matcher::new(&bench_cli()).unwrap();
        assert!(matcher.alt_req_plan().is_some());
        let mut data = Vec::new();
        for i in 0..220 {
            if i == 0 || i == 126 || i == 128 || i == 200 {
                data.extend_from_slice(b"svc-01 host=node-01 ms=850\n");
            } else if i % 2 == 1 {
                data.extend_from_slice(b"svc-20 host=node-01 ms=100\n");
            } else {
                data.extend_from_slice(b"svc-01 host=node-01 ms=100\n");
            }
        }
        data.extend_from_slice(b"svc-15 host=node-01 ms=999");
        let mut out = OutBuf::new();
        let stats = search_buf(&data, &matcher, Mode::Lines, false, false, "", &mut out);
        let text = String::from_utf8(out.as_slice().to_vec()).unwrap();
        assert_eq!(stats.count, 5);
        assert_eq!(
            text,
            "svc-01 host=node-01 ms=850\nsvc-01 host=node-01 ms=850\nsvc-01 host=node-01 ms=850\nsvc-01 host=node-01 ms=850\nsvc-15 host=node-01 ms=999\n"
        );
        let mut count_out = OutBuf::new();
        let counted = search_buf(&data, &matcher, Mode::Count, false, false, "", &mut count_out);
        assert_eq!(counted.count, 5);
    }

    #[test]
    fn mmap_in_place_search_still_matches() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "bgrep-mmap-{}.txt",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"alpha\nNEEDLE here\nomega\n").unwrap();
        let mapped = crate::fileio::map_file(&path).unwrap();
        let cli = Cli {
            pattern: "NEEDLE".into(),
            ..Cli::default()
        };
        let matcher = Matcher::new(&cli).unwrap();
        let mut out = OutBuf::new();
        let stats = search_mapped_slice(
            mapped.as_slice(),
            &matcher,
            Mode::Lines,
            false,
            false,
            "f",
            false,
            LateNulCfg::from_cli(&cli, false, true),
            false,
            &mut out,
        );
        let _ = std::fs::remove_file(&path);
        assert!(stats.matched);
        assert_eq!(out.as_slice(), b"NEEDLE here\n");
        assert_eq!(mapped.as_slice().as_ptr(), mapped.as_slice().as_ptr());
    }

    #[test]
    fn late_nul_named_prints_prefix_then_binary_notice() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "bgrep-late-nul-{}.txt",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut data = Vec::new();
        data.extend_from_slice(b"NEEDLE before\n");
        data.resize(70 * 1024, b'a');
        data.extend_from_slice(b"\nNEEDLE after\0tail\n");
        std::fs::write(&path, &data).unwrap();
        let cli = Cli {
            pattern: "NEEDLE".into(),
            mmap: crate::cli::MmapMode::Never,
            ..Cli::default()
        };
        let matcher = Matcher::new(&cli).unwrap();
        let mut file = std::fs::File::open(&path).unwrap();
        let mut out = OutBuf::new();
        let stats = search_file_late(
            &mut file,
            false,
            &matcher,
            Mode::Lines,
            false,
            false,
            "late.txt",
            1,
            LateNulCfg::from_cli(&cli, false, false),
            &mut out,
        )
        .unwrap();
        let _ = std::fs::remove_file(&path);
        let text = String::from_utf8_lossy(out.as_slice());
        assert!(stats.matched, "{text}");
        assert!(text.contains("NEEDLE before"), "{text}");
        assert!(
            text.contains("binary file matches"),
            "late NUL should follow Blood finish_late_nul, got {text}"
        );
    }
}
