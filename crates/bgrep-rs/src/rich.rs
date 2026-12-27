//! Remaining Blood/rg search and output modes: multiline, only-matching,
//! replace, context, JSON, stats, binary notices, and related flags.

use crate::cli::{Cli, Mode};
use crate::matcher::Matcher;
use crate::output::OutBuf;

#[derive(Default)]
pub struct RunStats {
    pub matched: bool,
    pub matches: u64,
    pub matched_lines: u64,
    pub files_searched: u64,
    pub files_matched: u64,
    pub bytes_searched: u64,
    pub bytes_printed: u64,
    pub started: Option<std::time::Instant>,
    pub file_bytes: u64,
    pub base_matches: u64,
    pub base_lines: u64,
    pub base_printed: u64,
}

pub fn search_rich(
    data: &[u8],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    explicit: bool,
    out: &mut OutBuf,
    stats: &mut RunStats,
) -> bool {
    if cli.max_count == Some(0) {
        return false;
    }
    stats.files_searched += 1;
    let binary_skip = first_nul(data).is_some() && !cli.text && !cli.null_data && !explicit && !cli.binary;
    if !binary_skip {
        stats.bytes_searched += data.len() as u64;
    }
    if stats.started.is_none() {
        stats.started = Some(std::time::Instant::now());
    }
    stats.file_bytes = data.len() as u64;
    stats.base_matches = stats.matches;
    stats.base_lines = stats.matched_lines;
    stats.base_printed = stats.bytes_printed;
    let shown = display_path(path, cli);
    if let Some(nul) = first_nul(data) {
        if !cli.text && !cli.null_data {
            if !explicit && !cli.binary {
                return false;
            }
            let before = &data[..nul];
            stats.file_bytes = before.len() as u64;
            let hit = search_records(before, matcher, cli, with_filename, &shown, out, stats);
            if hit || cli.binary || explicit {
                if hit && !cli.quiet && !cli.json {
                    write_binary_notice(out, with_filename, &shown, nul, false);
                }
            }
            if hit {
                stats.files_matched += 1;
            }
            return hit;
        }
    }
    let hit = search_records(data, matcher, cli, with_filename, &shown, out, stats);
    if hit {
        stats.files_matched += 1;
    }
    hit
}

fn search_records(
    data: &[u8],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
    stats: &mut RunStats,
) -> bool {
    if cli.max_count == Some(0) {
        return false;
    }
    if cli.multiline && !cli.null_data {
        return search_multiline(data, matcher, cli, with_filename, path, out, stats);
    }
    let term = if cli.null_data { 0u8 } else { b'\n' };
    let lines = split_records(data, term, cli.crlf);
    match cli.mode {
        Mode::Count | Mode::CountMatches => {
            let mut count = 0u64;
            for line in &lines {
                if cli.max_count == Some(0) {
                    break;
                }
                if cli.mode == Mode::CountMatches {
                    if cli.invert {
                        if matcher.is_match(&*line_for_match(cli, line.body)) {
                            count += 1;
                        }
                    } else {
                        count += matcher.find_all_spans(&*line_for_match(cli, line.body)).len() as u64;
                    }
                } else if matcher.is_match(&*line_for_match(cli, line.body)) {
                    count += 1;
                }
                if cli.max_count.map(|m| m > 0 && count >= m).unwrap_or(false) {
                    break;
                }
            }
            stats.matches += count;
            stats.matched_lines += count;
            if count > 0 || cli.include_zero {
                if !cli.quiet {
                    write_count(out, with_filename, path, count, cli);
                }
            }
            count > 0
        }
        Mode::FilesWithMatches => {
            let hit = lines.iter().any(|l| matcher.is_match(&*line_for_match(cli, l.body)));
            if hit && !cli.quiet {
                write_path(out, path, cli);
            }
            hit
        }
        Mode::FilesWithoutMatch => {
            let hit = lines.iter().any(|l| matcher.is_match(&*line_for_match(cli, l.body)));
            if !hit && !cli.quiet {
                write_path(out, path, cli);
            }
            !hit
        }
        Mode::Files => false,
        Mode::Lines => print_lines(&lines, matcher, cli, with_filename, path, out, stats),
    }
}

fn search_multiline(
    data: &[u8],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
    stats: &mut RunStats,
) -> bool {
    let spans = matcher.find_all_spans(data);
    if cli.mode == Mode::Count || cli.mode == Mode::CountMatches {
        let count = if cli.mode == Mode::CountMatches {
            spans.len() as u64
        } else {
            spans.len() as u64
        };
        if count > 0 || cli.include_zero {
            if !cli.quiet {
                write_count(out, with_filename, path, count, cli);
            }
        }
        stats.matches += count;
        return count > 0;
    }
    if spans.is_empty() {
        if cli.mode == Mode::FilesWithoutMatch && !cli.quiet {
            write_path(out, path, cli);
            return true;
        }
        return false;
    }
    if cli.mode == Mode::FilesWithMatches {
        if !cli.quiet {
            write_path(out, path, cli);
        }
        return true;
    }
    if cli.mode == Mode::FilesWithoutMatch {
        return false;
    }
    let printed_before = out.as_slice().len();
    if cli.json && !cli.quiet {
        write_json_begin(out, path);
    }
    for span in &spans {
        stats.matches += 1;
        stats.matched_lines += matched_line_count(data, span.start, span.end);
        if cli.quiet {
            continue;
        }
        if cli.only_matching || cli.replace.is_some() {
            let body = if let Some(repl) = &cli.replace {
                matcher.expand_replace(repl, data, span)
            } else {
                data[span.start..span.end].to_vec()
            };
            write_match_line(
                out,
                cli,
                matcher,
                with_filename,
                path,
                line_number_at(data, span.start),
                column_at(data, span.start),
                span.start as u64,
                &body,
            );
            continue;
        }
        let mut at = span.start;
        let end = span.end.max(span.start);
        while at < end || (at == span.start && span.start == span.end) {
            let line_start = match memchr::memrchr(b'\n', &data[..at]) {
                Some(i) => i + 1,
                None => 0,
            };
            let line_end = match memchr::memchr(b'\n', &data[at.min(data.len())..]) {
                Some(i) => at + i,
                None => data.len(),
            };
            write_match_line(
                out,
                cli,
                matcher,
                with_filename,
                path,
                line_number_at(data, line_start),
                column_at(data, span.start.max(line_start)),
                line_start as u64,
                &data[line_start..line_end],
            );
            if line_end >= data.len() || line_end + 1 >= end {
                break;
            }
            at = line_end + 1;
        }
    }
    if cli.json && !cli.quiet {
        stats.bytes_printed += out.as_slice().len().saturating_sub(printed_before) as u64;
        write_json_end(out, path, stats);
    }
    true
}

fn matched_line_count(data: &[u8], start: usize, end: usize) -> u64 {
    if start >= end || start >= data.len() {
        return 1;
    }
    let end = end.min(data.len());
    let mut lines = data[start..end].iter().filter(|&&b| b == b'\n').count() as u64;
    if data[end - 1] != b'\n' {
        lines += 1;
    }
    lines.max(1)
}

struct Rec<'a> {
    body: &'a [u8],
    start: usize,
    line_no: u64,
}

fn line_for_match<'a>(cli: &Cli, body: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
    if cli.crlf && body.contains(&b'\r') {
        std::borrow::Cow::Owned(
            body.iter()
                .map(|b| if *b == b'\r' { b'\n' } else { *b })
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(body)
    }
}

fn display_body<'a>(cli: &Cli, body: &'a [u8]) -> &'a [u8] {
    if cli.crlf {
        body.strip_suffix(b"\r").unwrap_or(body)
    } else {
        body
    }
}

fn split_records(data: &[u8], term: u8, crlf: bool) -> Vec<Rec<'_>> {
    let _ = crlf;
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut line_no = 1u64;
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == term {
            let end = i;
            out.push(Rec {
                body: &data[start..end],
                start,
                line_no,
            });
            i += 1;
            start = i;
            line_no += 1;
        } else {
            i += 1;
        }
    }
    if start < data.len() || data.is_empty() {
        if start < data.len() {
            let end = data.len();
            out.push(Rec {
                body: &data[start..end],
                start,
                line_no,
            });
        }
    }
    out
}

fn print_lines(
    lines: &[Rec<'_>],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
    stats: &mut RunStats,
) -> bool {
    let mut matched_idx = Vec::new();
    if cli.max_count != Some(0) {
        for (i, line) in lines.iter().enumerate() {
            if matcher.is_match(&*line_for_match(cli, line.body)) {
                matched_idx.push(i);
                if cli.max_count.map(|m| matched_idx.len() as u64 >= m).unwrap_or(false) {
                    break;
                }
            }
        }
    }
    if matched_idx.is_empty() {
        if cli.passthru {
            for line in lines {
                write_plain_line(out, cli, with_filename, path, line, false);
            }
        }
        return false;
    }
    let printed_before = out.as_slice().len();
    if cli.json && !cli.quiet {
        write_json_begin(out, path);
    } else if cli.heading == Some(true) && with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        out.push_byte(b'\n');
    }
    let context = cli.before > 0 || cli.after > 0;
    if context && !cli.passthru {
        print_context(lines, &matched_idx, matcher, cli, with_filename, path, out, stats);
        stats.bytes_printed += out.as_slice().len().saturating_sub(printed_before) as u64;
        if cli.json && !cli.quiet {
            write_json_end(out, path, stats);
        }
        return true;
    }
    let order: Vec<usize> = if cli.passthru {
        (0..lines.len()).collect()
    } else {
        matched_idx.clone()
    };
    for i in order {
        if cli.passthru && !matched_idx.contains(&i) {
            write_plain_line(out, cli, with_filename && cli.heading != Some(true), path, &lines[i], true);
            continue;
        }
        let line = &lines[i];
        stats.matched_lines += 1;
        if cli.json {
            stats.matches += matcher.find_all_spans(&*line_for_match(cli, line.body)).len() as u64;
            if !cli.quiet {
                write_json_match(
                    out,
                    cli,
                    path,
                    line.line_no,
                    line.start as u64,
                    line.body,
                    matcher,
                    cli.replace.as_deref(),
                );
            }
        } else if cli.only_matching || (cli.replace.is_some() && !cli.vimgrep) {
            let spans = matcher.find_all_spans(&*line_for_match(cli, line.body));
            if cli.invert && spans.is_empty() {
                stats.matches += 1;
                if !cli.quiet {
                    write_match_line(
                        out,
                        cli,
                        matcher,
                        with_filename && cli.heading != Some(true),
                        path,
                        line.line_no,
                        1,
                        line.start as u64,
                        line.body,
                    );
                }
                continue;
            }
            for span in spans {
                stats.matches += 1;
                if cli.quiet {
                    continue;
                }
                let piece = if let Some(repl) = &cli.replace {
                    let mut full = line.body.to_vec();
                    let rep = matcher.expand_replace(repl, line.body, &span);
                    if cli.only_matching || cli.replace.is_some() && cli.only_matching {
                        rep
                    } else {
                        full.splice(span.start..span.end, rep);
                        full
                    }
                } else {
                    line.body[span.start..span.end].to_vec()
                };
                write_match_line(
                    out,
                    cli,
                    matcher,
                    with_filename && cli.heading != Some(true),
                    path,
                    line.line_no,
                    (span.start + 1) as u64,
                    (line.start + span.start) as u64,
                    &piece,
                );
            }
        } else if cli.vimgrep {
            let spans = matcher.find_all_spans(&*line_for_match(cli, line.body));
            for span in spans {
                stats.matches += 1;
                if cli.quiet {
                    continue;
                }
                let body = if let Some(repl) = &cli.replace {
                    replace_all(line.body, matcher, repl)
                } else {
                    line.body.to_vec()
                };
                let column = if let Some(repl) = &cli.replace {
                    replaced_column(line.body, matcher, repl, span.start)
                } else {
                    (span.start + 1) as u64
                };
                write_match_line(
                    out,
                    cli,
                    matcher,
                    with_filename && cli.heading != Some(true),
                    path,
                    line.line_no,
                    column,
                    (line.start + span.start) as u64,
                    &body,
                );
            }
        } else {
            stats.matches += 1;
            if !cli.quiet {
                let body = if let Some(repl) = &cli.replace {
                    replace_all(line.body, matcher, repl)
                } else {
                    line.body.to_vec()
                };
                let column = matcher
                    .find_all_spans(line.body)
                    .first()
                    .map(|span| (span.start + 1) as u64)
                    .unwrap_or(1);
                write_match_line(
                    out,
                    cli,
                    matcher,
                    with_filename && cli.heading != Some(true),
                    path,
                    line.line_no,
                    column,
                    line.start as u64,
                    if cli.json { line.body } else { &body },
                );
            }
        }
    }
    stats.bytes_printed += out.as_slice().len().saturating_sub(printed_before) as u64;
    if cli.json && !cli.quiet {
        write_json_end(out, path, stats);
    }
    true
}

fn print_context(
    lines: &[Rec<'_>],
    matched_idx: &[usize],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    out: &mut OutBuf,
    stats: &mut RunStats,
) {
    let mut printed = vec![false; lines.len()];
    let mut last_printed: Option<usize> = None;
    for &i in matched_idx {
        let lo = i.saturating_sub(cli.before as usize);
        let hi = (i + cli.after as usize).min(lines.len().saturating_sub(1));
        if let Some(prev) = last_printed {
            if lo > prev + 1 {
                if let Some(sep) = &cli.context_separator {
                    out.extend(sep.as_bytes());
                    out.push_byte(b'\n');
                }
            }
        }
        for j in lo..=hi {
            if printed[j] {
                continue;
            }
            printed[j] = true;
            last_printed = Some(j);
            let is_match = matcher.is_match(&*line_for_match(cli, lines[j].body));
            if is_match {
                stats.matched_lines += 1;
                if cli.invert {
                    stats.matches += matcher
                        .find_all_spans(&*line_for_match(cli, lines[j].body))
                        .len() as u64;
                } else {
                    stats.matches += matcher
                        .find_all_spans(&*line_for_match(cli, lines[j].body))
                        .len()
                        .max(1) as u64;
                }
            }
            if cli.json {
                if is_match {
                    write_json_match(
                        out,
                        cli,
                        path,
                        lines[j].line_no,
                        lines[j].start as u64,
                        lines[j].body,
                        matcher,
                        cli.replace.as_deref(),
                    );
                } else {
                    write_json_context(
                        out,
                        cli,
                        path,
                        lines[j].line_no,
                        lines[j].start as u64,
                        lines[j].body,
                        matcher,
                    );
                }
            } else if is_match && (cli.only_matching || cli.replace.is_some() || cli.column) {
                write_context_match(
                    out,
                    matcher,
                    cli,
                    with_filename && cli.heading != Some(true),
                    path,
                    &lines[j],
                );
            } else if !is_match && cli.invert && (cli.only_matching || cli.replace.is_some() || cli.column)
            {
                write_context_inverted(
                    out,
                    matcher,
                    cli,
                    with_filename && cli.heading != Some(true),
                    path,
                    &lines[j],
                );
            } else {
                write_plain_line(
                    out,
                    cli,
                    with_filename && cli.heading != Some(true),
                    path,
                    &lines[j],
                    !is_match,
                );
            }
        }
    }
}

fn replaced_column(line: &[u8], matcher: &Matcher, repl: &str, start: usize) -> u64 {
    let spans = matcher.find_all_spans(line);
    let mut at = 0usize;
    let mut out_at = 0usize;
    for span in spans {
        if span.start >= start {
            break;
        }
        out_at += span.start.saturating_sub(at);
        out_at += matcher.expand_replace(repl, line, &span).len();
        at = span.end.max(span.start);
    }
    out_at += start.saturating_sub(at);
    (out_at as u64) + 1
}

fn write_context_match(
    out: &mut OutBuf,
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    line: &Rec<'_>,
) {
    let spans = matcher.find_all_spans(&*line_for_match(cli, line.body));
    if cli.invert {
        let body = if let Some(repl) = &cli.replace {
            replace_all(line.body, matcher, repl)
        } else {
            line.body.to_vec()
        };
        write_plain_line_body(out, cli, with_filename, path, line, &body, false);
        return;
    }
    if cli.only_matching {
        if cli.invert && spans.is_empty() {
            write_match_line(
                out,
                cli,
                matcher,
                with_filename,
                path,
                line.line_no,
                1,
                line.start as u64,
                line.body,
            );
            return;
        }
        for span in spans {
            let piece = if let Some(repl) = &cli.replace {
                matcher.expand_replace(repl, line.body, &span)
            } else {
                line.body[span.start..span.end].to_vec()
            };
            write_match_line(
                out,
                cli,
                matcher,
                with_filename,
                path,
                line.line_no,
                (span.start + 1) as u64,
                (line.start + span.start) as u64,
                &piece,
            );
        }
        return;
    }
    let body = if let Some(repl) = &cli.replace {
        replace_all(line.body, matcher, repl)
    } else {
        line.body.to_vec()
    };
    let column = spans
        .first()
        .map(|span| (span.start + 1) as u64)
        .unwrap_or(1);
    write_match_line(
        out,
        cli,
        matcher,
        with_filename,
        path,
        line.line_no,
        column,
        line.start as u64,
        &body,
    );
}

fn write_context_inverted(
    out: &mut OutBuf,
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    line: &Rec<'_>,
) {
    let spans = matcher.find_all_spans(&*line_for_match(cli, line.body));
    if cli.only_matching {
        for span in &spans {
            let piece = if let Some(repl) = &cli.replace {
                matcher.expand_replace(repl, line.body, span)
            } else {
                line.body[span.start..span.end].to_vec()
            };
            write_match_line(
                out,
                cli,
                matcher,
                with_filename,
                path,
                line.line_no,
                (span.start + 1) as u64,
                (line.start + span.start) as u64,
                &piece,
            );
        }
        return;
    }
    if cli.replace.is_some() && !cli.column {
        let body = replace_all(line.body, matcher, cli.replace.as_deref().unwrap_or(""));
        write_plain_line_body(out, cli, with_filename, path, line, &body, true);
        return;
    }
    let column = spans
        .first()
        .map(|span| (span.start + 1) as u64)
        .unwrap_or(1);
    write_context_column_line(out, cli, with_filename, path, line, column);
}

fn write_plain_line_body(
    out: &mut OutBuf,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    line: &Rec<'_>,
    body: &[u8],
    context: bool,
) {
    let sep = if context {
        &cli.field_context_sep
    } else {
        &cli.field_match_sep
    };
    if with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        out.extend(sep);
    }
    if cli.line_number {
        paint_number(out, cli, cli.colors.line, line.line_no);
        out.extend(sep);
    }
    out.extend(display_body(cli, body));
    push_line_end(out, cli, body);
}

fn write_context_column_line(
    out: &mut OutBuf,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    line: &Rec<'_>,
    column: u64,
) {
    let sep = &cli.field_context_sep;
    if with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        out.extend(sep);
    }
    if cli.line_number {
        paint_number(out, cli, cli.colors.line, line.line_no);
        out.extend(sep);
    }
    if cli.column {
        paint_number(out, cli, cli.colors.column, column);
        out.extend(sep);
    }
    out.extend(display_body(cli, line.body));
    push_line_end(out, cli, line.body);
}

fn push_line_end(out: &mut OutBuf, cli: &Cli, piece: &[u8]) {
    if cli.null_data {
        out.push_byte(0);
    } else if cli.crlf && (cli.only_matching || piece.contains(&b'\r')) {
        out.extend(b"\r\n");
    } else {
        out.push_byte(b'\n');
    }
}

fn replace_all(line: &[u8], matcher: &Matcher, repl: &str) -> Vec<u8> {
    let spans = matcher.find_all_spans(line);
    if spans.is_empty() {
        return line.to_vec();
    }
    let mut out = Vec::new();
    let mut at = 0usize;
    for span in spans {
        if span.start >= at {
            out.extend_from_slice(&line[at..span.start]);
            out.extend(matcher.expand_replace(repl, line, &span));
            at = span.end.max(span.start);
        }
    }
    out.extend_from_slice(&line[at..]);
    out
}

fn write_match_line(
    out: &mut OutBuf,
    cli: &Cli,
    matcher: &Matcher,
    with_filename: bool,
    path: &str,
    line_no: u64,
    column: u64,
    offset: u64,
    body: &[u8],
) {
    if cli.json {
        write_json_match(
            out,
            cli,
            path,
            line_no,
            offset,
            body,
            matcher,
            cli.replace.as_deref(),
        );
        return;
    }
    let mut line = display_body(cli, body).to_vec();
    if cli.trim {
        let n = line.iter().take_while(|b| b.is_ascii_whitespace()).count();
        line.drain(..n);
    }
    let mut omitted = false;
    if let Some(max) = cli.max_columns {
        if line.len() as u64 > max {
            if cli.max_columns_preview {
                line.truncate(max as usize);
                line.extend_from_slice(b" [... omitted end of long line]");
            } else if cli.column || cli.vimgrep {
                let n = matcher.find_all_spans(body).len();
                line = format!("[Omitted long line with {n} matches]").into_bytes();
                omitted = true;
            } else {
                line = b"[Omitted long matching line]".to_vec();
            }
        }
    }
    if with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        out.extend(&cli.field_match_sep);
    }
    if cli.line_number {
        paint_number(out, cli, cli.colors.line, line_no);
        out.extend(&cli.field_match_sep);
    }
    if cli.column && !omitted {
        paint_number(out, cli, cli.colors.column, column);
        out.extend(&cli.field_match_sep);
    }
    if cli.byte_offset {
        paint_number(out, cli, cli.colors.column, offset);
        out.extend(&cli.field_match_sep);
    }
    let spans: Vec<(usize, usize)> = if cli.color_enabled() {
        matcher
            .find_all_spans(&line)
            .into_iter()
            .map(|s| (s.start, s.end))
            .collect()
    } else {
        Vec::new()
    };
    let painted = crate::color::paint_line(cli, &line, &spans);
    out.extend(&painted);
    push_line_end(out, cli, body);
}

fn paint_number(out: &mut OutBuf, cli: &Cli, spec: crate::color::ColorSpec, n: u64) {
    if cli.color_enabled() && !spec.is_empty() {
        crate::color::push_color_open(out.buf_mut(), spec);
        out.extend(n.to_string().as_bytes());
        crate::color::push_reset(out.buf_mut());
    } else {
        out.extend(n.to_string().as_bytes());
    }
}

fn write_plain_line(
    out: &mut OutBuf,
    cli: &Cli,
    with_filename: bool,
    path: &str,
    line: &Rec<'_>,
    context: bool,
) {
    let sep = if context {
        &cli.field_context_sep
    } else {
        &cli.field_match_sep
    };
    if with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        out.extend(sep);
    }
    if cli.line_number {
        paint_number(out, cli, cli.colors.line, line.line_no);
        out.extend(sep);
    }
    if cli.byte_offset {
        paint_number(out, cli, cli.colors.column, line.start as u64);
        out.extend(sep);
    }
    let mut body = display_body(cli, line.body).to_vec();
    if cli.trim {
        let n = body.iter().take_while(|b| b.is_ascii_whitespace()).count();
        body.drain(..n);
    }
    if let Some(max) = cli.max_columns {
        if body.len() as u64 > max {
            if cli.max_columns_preview {
                body.truncate(max as usize);
                body.extend_from_slice(b" [... omitted end of long line]");
            } else {
                body = if context {
                    b"[Omitted long context line]".to_vec()
                } else {
                    b"[Omitted long matching line]".to_vec()
                };
            }
        }
    }
    out.extend(&body);
    push_line_end(out, cli, line.body);
}

fn write_count(out: &mut OutBuf, with_filename: bool, path: &str, count: u64, cli: &Cli) {
    if with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        if cli.null_sep {
            out.push_byte(0);
        } else {
            out.push_byte(b':');
        }
    }
    out.extend(count.to_string().as_bytes());
    out.push_byte(if cli.null_data { 0 } else { b'\n' });
}

fn write_path(out: &mut OutBuf, path: &str, cli: &Cli) {
    crate::color::push_path(out.buf_mut(), path, cli);
    out.push_byte(if cli.null_sep { 0 } else { b'\n' });
}

fn write_binary_notice(out: &mut OutBuf, with_filename: bool, path: &str, at: usize, stopped: bool) {
    if with_filename {
        out.extend(path.as_bytes());
        out.extend(b": ");
    }
    if stopped {
        out.extend(b"WARNING: stopped searching binary file after match (found \"\\0\" byte around offset ");
    } else {
        out.extend(b"binary file matches (found \"\\0\" byte around offset ");
    }
    out.extend(at.to_string().as_bytes());
    out.extend(b")\n");
}

fn write_json_begin(out: &mut OutBuf, path: &str) {
    out.extend(br#"{"type":"begin","data":{"path":"#);
    write_json_data(out, path.as_bytes());
    out.extend(b"}}\n");
}

fn write_json_line_number(out: &mut OutBuf, cli: &Cli, line_no: u64) {
    out.extend(br#","line_number":"#);
    if cli.no_line_number {
        out.extend(b"null");
    } else {
        out.extend(line_no.to_string().as_bytes());
    }
}

fn write_json_submatches(
    out: &mut OutBuf,
    body: &[u8],
    matcher: &Matcher,
    replace: Option<&str>,
) {
    out.extend(br#","submatches":["#);
    let spans = matcher.find_all_spans(body);
    for (i, span) in spans.iter().enumerate() {
        if i > 0 {
            out.push_byte(b',');
        }
        out.extend(br#"{"match":"#);
        write_json_data(out, &body[span.start..span.end]);
        if let Some(repl) = replace {
            let expanded = matcher.expand_replace(repl, body, span);
            out.extend(br#","replacement":"#);
            write_json_data(out, &expanded);
        }
        out.extend(br#","start":"#);
        out.extend(span.start.to_string().as_bytes());
        out.extend(br#","end":"#);
        out.extend(span.end.to_string().as_bytes());
        out.push_byte(b'}');
    }
    out.extend(b"]");
}

fn write_json_match(
    out: &mut OutBuf,
    cli: &Cli,
    path: &str,
    line_no: u64,
    offset: u64,
    body: &[u8],
    matcher: &Matcher,
    replace: Option<&str>,
) {
    out.extend(br#"{"type":"match","data":{"path":"#);
    write_json_data(out, path.as_bytes());
    out.extend(br#","lines":"#);
    let mut line = body.to_vec();
    if !line.ends_with(&[b'\n']) {
        line.push(b'\n');
    }
    write_json_data(out, &line);
    write_json_line_number(out, cli, line_no);
    out.extend(br#","absolute_offset":"#);
    out.extend(offset.to_string().as_bytes());
    write_json_submatches(out, body, matcher, replace);
    out.extend(b"}}\n");
}

fn write_json_context(
    out: &mut OutBuf,
    cli: &Cli,
    path: &str,
    line_no: u64,
    offset: u64,
    body: &[u8],
    matcher: &Matcher,
) {
    out.extend(br#"{"type":"context","data":{"path":"#);
    write_json_data(out, path.as_bytes());
    out.extend(br#","lines":"#);
    let mut line = body.to_vec();
    line.push(b'\n');
    write_json_data(out, &line);
    write_json_line_number(out, cli, line_no);
    out.extend(br#","absolute_offset":"#);
    out.extend(offset.to_string().as_bytes());
    write_json_submatches(out, body, matcher, None);
    out.extend(b"}}\n");
}

fn write_json_end(out: &mut OutBuf, path: &str, stats: &RunStats) {
    out.extend(br#"{"type":"end","data":{"path":"#);
    write_json_data(out, path.as_bytes());
    out.extend(br#","binary_offset":null,"stats":{"elapsed":"#);
    let elapsed = stats
        .started
        .map(elapsed_ns_since)
        .unwrap_or(0);
    push_json_duration(out, elapsed, false);
    let matches = stats.matches.saturating_sub(stats.base_matches);
    let matched_lines = stats.matched_lines.saturating_sub(stats.base_lines);
    let bytes_printed = stats.bytes_printed.saturating_sub(stats.base_printed);
    out.extend(br#","searches":1,"searches_with_match":"#);
    out.extend(if matched_lines > 0 || matches > 0 {
        b"1"
    } else {
        b"0"
    });
    out.extend(br#","bytes_searched":"#);
    out.extend(stats.file_bytes.to_string().as_bytes());
    out.extend(br#","bytes_printed":"#);
    out.extend(bytes_printed.to_string().as_bytes());
    out.extend(br#","matched_lines":"#);
    out.extend(matched_lines.to_string().as_bytes());
    out.extend(br#","matches":"#);
    out.extend(matches.to_string().as_bytes());
    out.extend(b"}}}\n");
}

pub fn json_summary_wanted(cli: &Cli) -> bool {
    cli.json && cli.mode == Mode::Lines
}

fn write_json_data(out: &mut OutBuf, data: &[u8]) {
    if std::str::from_utf8(data).is_ok() {
        out.extend(br#"{"text":""#);
        out.extend(json_escape(data).as_bytes());
        out.extend(br#""}"#);
    } else {
        out.extend(br#"{"bytes":""#);
        out.extend(base64(data).as_bytes());
        out.extend(br#""}"#);
    }
}

fn base64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < data.len() {
        let b0 = data[i];
        let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };
        out.push(T[(b0 >> 2) as usize] as char);
        out.push(T[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < data.len() {
            out.push(T[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < data.len() {
            out.push(T[(b2 & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

pub fn elapsed_ns_since(start: std::time::Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

fn push_json_duration(out: &mut OutBuf, total_ns: u64, human_first: bool) {
    let secs = total_ns / 1_000_000_000;
    let nanos = total_ns % 1_000_000_000;
    let human = format_stats_secs(total_ns);
    if human_first {
        out.extend(br#"{"human":""#);
        out.extend(human.as_bytes());
        out.extend(br#"s","nanos":"#);
        out.extend(nanos.to_string().as_bytes());
        out.extend(br#","secs":"#);
        out.extend(secs.to_string().as_bytes());
        out.push_byte(b'}');
    } else {
        out.extend(br#"{"secs":"#);
        out.extend(secs.to_string().as_bytes());
        out.extend(br#","nanos":"#);
        out.extend(nanos.to_string().as_bytes());
        out.extend(br#","human":""#);
        out.extend(human.as_bytes());
        out.extend(br#"s"}"#);
    }
}

fn format_stats_secs(total_ns: u64) -> String {
    let secs = total_ns / 1_000_000_000;
    let nanos = total_ns % 1_000_000_000;
    let usec_raw = (nanos + 500) / 1000;
    let (h_secs, h_usec) = if usec_raw >= 1_000_000 {
        (secs + 1, 0)
    } else {
        (secs, usec_raw)
    };
    format!("{h_secs}.{h_usec:06}")
}

pub fn write_json_summary(out: &mut OutBuf, stats: &RunStats, elapsed_ns: u64) {
    out.extend(br#"{"data":{"elapsed_total":"#);
    push_json_duration(out, elapsed_ns, true);
    out.extend(br#","stats":{"bytes_printed":"#);
    out.extend(stats.bytes_printed.to_string().as_bytes());
    out.extend(br#","bytes_searched":"#);
    out.extend(stats.bytes_searched.to_string().as_bytes());
    out.extend(br#","elapsed":"#);
    push_json_duration(out, elapsed_ns, true);
    out.extend(br#","matched_lines":"#);
    out.extend(stats.matched_lines.to_string().as_bytes());
    out.extend(br#","matches":"#);
    out.extend(stats.matches.to_string().as_bytes());
    out.extend(br#","searches":"#);
    out.extend(stats.files_searched.to_string().as_bytes());
    out.extend(br#","searches_with_match":"#);
    out.extend(stats.files_matched.to_string().as_bytes());
    out.extend(br#"}},"type":"summary"}"#);
    out.push_byte(b'\n');
}

fn json_escape(body: &[u8]) -> String {
    let mut s = String::new();
    for &b in body {
        match b {
            b'\\' => s.push_str("\\\\"),
            b'"' => s.push_str("\\\""),
            b'\n' => s.push_str("\\n"),
            b'\r' => s.push_str("\\r"),
            b'\t' => s.push_str("\\t"),
            _ if b < 0x20 => s.push_str(&format!("\\u{b:04x}")),
            _ => s.push(b as char),
        }
    }
    s
}

pub fn write_stats(out: &mut OutBuf, stats: &RunStats, total_ns: u64) {
    let search_ns = stats
        .started
        .map(|start| start.elapsed().as_nanos() as u64)
        .unwrap_or(0);
    out.extend(
        format!(
            "\n{} matches\n{} matched lines\n{} files contained matches\n{} files searched\n{} bytes printed\n{} bytes searched\n{:.6} seconds spent searching\n{:.6} seconds total\n",
            stats.matches,
            stats.matched_lines,
            stats.files_matched,
            stats.files_searched,
            stats.bytes_printed,
            stats.bytes_searched,
            search_ns as f64 / 1_000_000_000.0,
            total_ns as f64 / 1_000_000_000.0,
        )
        .as_bytes(),
    );
}

fn display_path(path: &str, cli: &Cli) -> String {
    if let Some(sep) = cli.path_separator {
        path.replace(['/', '\\'], &(sep as char).to_string())
    } else {
        path.to_string()
    }
}

fn first_nul(data: &[u8]) -> Option<usize> {
    memchr::memchr(0, data)
}

fn line_number_at(data: &[u8], at: usize) -> u64 {
    1 + data[..at.min(data.len())].iter().filter(|&&b| b == b'\n').count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use crate::matcher::Matcher;
    use crate::output::OutBuf;

    fn run(cli: Cli, data: &[u8]) -> String {
        let m = Matcher::new(&cli).unwrap();
        let mut out = OutBuf::new();
        let mut stats = RunStats::default();
        search_rich(data, &m, &cli, false, "f", true, &mut out, &mut stats);
        String::from_utf8_lossy(out.as_slice()).into_owned()
    }

    #[test]
    fn only_matching_prints_spans() {
        let cli = Cli {
            pattern: "ab".into(),
            only_matching: true,
            ..Cli::default()
        };
        assert_eq!(run(cli, b"xxab yyab\n"), "ab\nab\n");
    }

    #[test]
    fn context_prints_neighbors() {
        let cli = Cli {
            pattern: "hit".into(),
            before: 1,
            after: 1,
            ..Cli::default()
        };
        let got = run(cli, b"a\nhit\nb\nc\n");
        assert!(got.contains("a\n"));
        assert!(got.contains("hit\n"));
        assert!(got.contains("b\n"));
    }

    #[test]
    fn multiline_matches_across_lines() {
        let cli = Cli {
            pattern: r"foo\nbar".into(),
            multiline: true,
            ..Cli::default()
        };
        let m = Matcher::new(&cli).unwrap();
        assert!(m.is_match(b"foo\nbar"));
    }

    #[test]
    fn invert_still_selects_non_matches() {
        let cli = Cli {
            pattern: "hit".into(),
            invert: true,
            ..Cli::default()
        };
        let got = run(cli, b"hit\nmiss\n");
        assert!(got.contains("miss"));
        assert!(!got.contains("hit\n") || got.contains("miss"));
    }

    #[test]
    fn json_replace_attaches_replacement_objects() {
        let cli = Cli {
            pattern: "foo".into(),
            json: true,
            replace: Some("bar".into()),
            ..Cli::default()
        };
        let got = run(cli, b"foo\n");
        assert!(
            got.contains("\"replacement\":{\"text\":\"bar\"}"),
            "expected replacement object, got {got}"
        );
        let mut summary = OutBuf::new();
        write_json_summary(&mut summary, &RunStats::default(), 1_500_000_000);
        let text = String::from_utf8_lossy(summary.as_slice());
        assert!(text.contains("\"nanos\":500000000"), "{text}");
        assert!(text.contains("\"secs\":1"), "{text}");
        assert!(!text.contains("\"human\":\"0s\",\"nanos\":0"), "{text}");
    }

    #[test]
    fn color_always_emits_ansi_roles() {
        let cli = Cli {
            pattern: "hit".into(),
            color: crate::cli::ColorWhen::Always,
            line_number: true,
            ..Cli::default()
        };
        let got = run(cli, b"hit\n");
        assert!(got.contains("\u{1b}["), "expected ANSI codes, got {got:?}");
        assert!(got.contains("hit"));
    }
}

fn column_at(data: &[u8], at: usize) -> u64 {
    let start = data[..at.min(data.len())]
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    (at - start + 1) as u64
}
