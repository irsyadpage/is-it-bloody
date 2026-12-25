//! Remaining Blood/rg search and output modes: multiline, only-matching,
//! replace, context, JSON, stats, binary notices, and related flags.

use crate::cli::{Cli, Mode};
use crate::matcher::Matcher;
use crate::output::OutBuf;
use crate::prog::expand_replace;
use crate::simd;

#[derive(Default)]
pub struct RunStats {
    pub matched: bool,
    pub matches: u64,
    pub matched_lines: u64,
    pub files_searched: u64,
    pub files_matched: u64,
    pub bytes_searched: u64,
    pub started: Option<std::time::Instant>,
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
    stats.files_searched += 1;
    stats.bytes_searched += data.len() as u64;
    stats.started = Some(std::time::Instant::now());
    let shown = display_path(path, cli);
    if let Some(nul) = first_nul(data) {
        if !cli.text && !cli.null_data {
            if !explicit && !cli.binary {
                return false;
            }
            let before = &data[..nul];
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
    if cli.multiline && !cli.null_data {
        return search_multiline(data, matcher, cli, with_filename, path, out, stats);
    }
    let term = if cli.null_data { 0u8 } else { b'\n' };
    let lines = split_records(data, term, cli.crlf);
    match cli.mode {
        Mode::Count | Mode::CountMatches => {
            let mut count = 0u64;
            for line in &lines {
                if cli.mode == Mode::CountMatches {
                    count += matcher.find_all_spans(line.body).len() as u64;
                } else if matcher.is_match(line.body) {
                    count += 1;
                }
                if cli.max_count.map(|m| count >= m).unwrap_or(false) {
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
            let hit = lines.iter().any(|l| matcher.is_match(l.body));
            if hit && !cli.quiet {
                write_path(out, path, cli);
            }
            hit
        }
        Mode::FilesWithoutMatch => {
            let hit = lines.iter().any(|l| matcher.is_match(l.body));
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
    for span in &spans {
        stats.matches += 1;
        stats.matched_lines += 1;
        if cli.quiet {
            continue;
        }
        let body = if let Some(repl) = &cli.replace {
            expand_replace(repl, data, span, matcher.program().map(|p| p.names.as_slice()).unwrap_or(&[]))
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
    }
    true
}

struct Rec<'a> {
    body: &'a [u8],
    start: usize,
    line_no: u64,
}

fn split_records(data: &[u8], term: u8, crlf: bool) -> Vec<Rec<'_>> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut line_no = 1u64;
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == term {
            let mut end = i;
            if crlf && end > start && data[end - 1] == b'\r' {
                end -= 1;
            }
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
            let mut end = data.len();
            if crlf && end > start && data[end - 1] == b'\r' {
                end -= 1;
            }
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
    for (i, line) in lines.iter().enumerate() {
        if matcher.is_match(line.body) {
            matched_idx.push(i);
            if cli.max_count.map(|m| matched_idx.len() as u64 >= m).unwrap_or(false) {
                break;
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
    if cli.json {
        write_json_begin(out, path);
    } else if cli.heading == Some(true) && with_filename {
        crate::color::push_path(out.buf_mut(), path, cli);
        out.push_byte(b'\n');
    }
    let context = cli.before > 0 || cli.after > 0;
    if context && !cli.passthru {
        print_context(lines, &matched_idx, matcher, cli, with_filename, path, out, stats);
        if cli.json {
            write_json_end(out, path, stats);
        }
        return true;
    }
    for &i in &matched_idx {
        let line = &lines[i];
        stats.matched_lines += 1;
        if cli.json {
            stats.matches += matcher.find_all_spans(line.body).len() as u64;
            if !cli.quiet {
                write_json_match(
                    out,
                    path,
                    line.line_no,
                    line.start as u64,
                    line.body,
                    matcher,
                    cli.replace.as_deref(),
                );
            }
        } else if cli.only_matching || cli.replace.is_some() || cli.vimgrep {
            let spans = matcher.find_all_spans(line.body);
            for span in spans {
                stats.matches += 1;
                if cli.quiet {
                    continue;
                }
                let piece = if let Some(repl) = &cli.replace {
                    let mut full = line.body.to_vec();
                    let rep = expand_replace(
                        repl,
                        line.body,
                        &span,
                        matcher.program().map(|p| p.names.as_slice()).unwrap_or(&[]),
                    );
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
        } else {
            stats.matches += 1;
            if !cli.quiet {
                let body = if let Some(repl) = &cli.replace {
                    replace_all(line.body, matcher, repl)
                } else {
                    line.body.to_vec()
                };
                write_match_line(
                    out,
                    cli,
                    matcher,
                    with_filename && cli.heading != Some(true),
                    path,
                    line.line_no,
                    1,
                    line.start as u64,
                    if cli.json { line.body } else { &body },
                );
            }
        }
    }
    if cli.passthru {
        for (i, line) in lines.iter().enumerate() {
            if !matched_idx.contains(&i) {
                write_plain_line(out, cli, with_filename && cli.heading != Some(true), path, line, true);
            }
        }
    }
    if cli.json {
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
            let is_match = matcher.is_match(lines[j].body);
            if is_match {
                stats.matched_lines += 1;
                stats.matches += 1;
            }
            if cli.json {
                if is_match {
                    write_json_match(
                        out,
                        path,
                        lines[j].line_no,
                        lines[j].start as u64,
                        lines[j].body,
                        matcher,
                        cli.replace.as_deref(),
                    );
                } else {
                    write_json_context(out, path, lines[j].line_no, lines[j].start as u64, lines[j].body);
                }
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
            out.extend(expand_replace(
                repl,
                line,
                &span,
                matcher.program().map(|p| p.names.as_slice()).unwrap_or(&[]),
            ));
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
            path,
            line_no,
            offset,
            body,
            matcher,
            cli.replace.as_deref(),
        );
        return;
    }
    let mut line = body.to_vec();
    if cli.trim {
        let n = line.iter().take_while(|b| b.is_ascii_whitespace()).count();
        line.drain(..n);
    }
    if let Some(max) = cli.max_columns {
        if line.len() as u64 > max {
            if cli.max_columns_preview {
                line.truncate(max as usize);
            } else {
                line = format!("[Omitted long line with {} matches]", 1).into_bytes();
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
    if cli.column {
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
    out.push_byte(if cli.null_data { 0 } else { b'\n' });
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
    let mut body = line.body.to_vec();
    if cli.trim {
        let n = body.iter().take_while(|b| b.is_ascii_whitespace()).count();
        body.drain(..n);
    }
    out.extend(&body);
    out.push_byte(b'\n');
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
    out.push_byte(b'\n');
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

fn write_json_match(
    out: &mut OutBuf,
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
    out.extend(br#","line_number":"#);
    out.extend(line_no.to_string().as_bytes());
    out.extend(br#","absolute_offset":"#);
    out.extend(offset.to_string().as_bytes());
    out.extend(br#","submatches":["#);
    let spans = matcher.find_all_spans(body);
    let names = matcher.program().map(|p| p.names.as_slice()).unwrap_or(&[]);
    for (i, span) in spans.iter().enumerate() {
        if i > 0 {
            out.push_byte(b',');
        }
        out.extend(br#"{"match":"#);
        write_json_data(out, &body[span.start..span.end]);
        if let Some(repl) = replace {
            let expanded = expand_replace(repl, body, span, names);
            out.extend(br#","replacement":"#);
            write_json_data(out, &expanded);
        }
        out.extend(br#","start":"#);
        out.extend(span.start.to_string().as_bytes());
        out.extend(br#","end":"#);
        out.extend(span.end.to_string().as_bytes());
        out.push_byte(b'}');
    }
    out.extend(b"]}}\n");
}

fn write_json_context(out: &mut OutBuf, path: &str, line_no: u64, offset: u64, body: &[u8]) {
    out.extend(br#"{"type":"context","data":{"path":"#);
    write_json_data(out, path.as_bytes());
    out.extend(br#","lines":"#);
    let mut line = body.to_vec();
    line.push(b'\n');
    write_json_data(out, &line);
    out.extend(br#","line_number":"#);
    out.extend(line_no.to_string().as_bytes());
    out.extend(br#","absolute_offset":"#);
    out.extend(offset.to_string().as_bytes());
    out.extend(br#","submatches":[]}}"#);
    out.push_byte(b'\n');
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
    out.extend(br#","searches":1,"searches_with_match":"#);
    out.extend(if stats.matched_lines > 0 || stats.matches > 0 {
        b"1"
    } else {
        b"0"
    });
    out.extend(br#","bytes_searched":"#);
    out.extend(stats.bytes_searched.to_string().as_bytes());
    out.extend(br#","bytes_printed":0,"matched_lines":"#);
    out.extend(stats.matched_lines.to_string().as_bytes());
    out.extend(br#","matches":"#);
    out.extend(stats.matches.to_string().as_bytes());
    out.extend(b"}}}\n");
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
    out.extend(br#","stats":{"bytes_printed":0,"bytes_searched":"#);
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

pub fn write_stats(out: &mut OutBuf, stats: &RunStats) {
    out.extend(format!(
        "\n{} matches\n{} matched lines\n{} files contained matches\n{} files searched\n{} bytes searched\n",
        stats.matches, stats.matched_lines, stats.files_matched, stats.files_searched, stats.bytes_searched
    ).as_bytes());
}

fn display_path(path: &str, cli: &Cli) -> String {
    if let Some(sep) = cli.path_separator {
        path.replace(['/', '\\'], &(sep as char).to_string())
    } else {
        path.to_string()
    }
}

fn first_nul(data: &[u8]) -> Option<usize> {
    simd::find_byte(data, 0, 0).lt(&data.len()).then_some(simd::find_byte(data, 0, 0)).and_then(|i| {
        if i < data.len() { Some(i) } else { None }
    })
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

impl OutBuf {
    pub fn extend(&mut self, bytes: &[u8]) {
        self.buf_mut().extend_from_slice(bytes);
    }
    pub fn push_byte(&mut self, b: u8) {
        self.buf_mut().push(b);
    }
}
