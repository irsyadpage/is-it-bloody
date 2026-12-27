//! `bgrep-rs` is the fast Rust implementation of Blood `bgrep`.
//!
//! The benchmark asks whether Blood `bgrep` is fast because of the Blood
//! language, or because of its search strategy. This program does the same
//! job and tries to go as fast as Rust reasonably can. The close port of
//! Blood's own strategy will live in a separate crate.

mod cache;
mod cli;
mod color;
mod encoding;
mod fileio;
mod freq;
mod ignore;
mod literal;
mod matcher;
mod output;
mod rich;
mod search;
mod simd;
mod types;
mod walk;
mod zip;

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cli::{Cli, Mode};
use fileio::{looks_binary, mmap_always, read_file, with_file_at, with_file_bytes};
use matcher::Matcher;
use output::{OutBuf, Printer};
use search::{
    count_buf_parallel, count_path_parallel_checked,
    search_buf, search_path_stream,
};
use walk::{collect_files, SearchPath};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            if !cli::argv_has_no_messages(&std::env::args().skip(1).collect::<Vec<_>>()) {
                let _ = writeln!(io::stderr(), "bgrep-rs: {err}");
            }
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let run_start = std::time::Instant::now();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = cli::load_config_args(&raw)?;
    let cli = Cli::parse(args)?;
    for name in cli.types.iter().chain(cli.types_not.iter()) {
        if !cli.type_table.known(name) {
            return Err(format!("unrecognized file type: {name}"));
        }
    }
    if cli.help {
        print!("{}", cli::HELP);
        return Ok(ExitCode::SUCCESS);
    }
    if cli.version {
        println!("bgrep-rs {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    if cli.type_list {
        print!("{}", cli.type_table.list_text());
        return Ok(ExitCode::SUCCESS);
    }

    fileio::set_mmap_policy(
        cli.mmap == crate::cli::MmapMode::Never,
        cli.mmap == crate::cli::MmapMode::Always,
    );

    if cli.files_mode || cli.mode == Mode::Files {
        let paths = if cli.paths.is_empty() {
            vec![".".to_string()]
        } else {
            cli.paths.clone()
        };
        let files = collect_files(&paths, &cli)?;
        let stdout = io::stdout();
        let mut lock = io::BufWriter::with_capacity(256 * 1024, stdout.lock());
        for file in &files {
            let shown = apply_path_sep(&file.display, &cli);
            let _ = lock.write_all(shown.as_bytes());
            let _ = lock.write_all(if cli.null_sep { b"\0" } else { b"\n" });
        }
        let _ = lock.flush();
        return Ok(if files.is_empty() {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        });
    }

    // ripgrep and Blood bgrep treat -m 0 as no matches, including --json/--stats,
    // and they skip regex compilation so an invalid pattern is not an error.
    if cli.max_count == Some(0) {
        return Ok(ExitCode::from(1));
    }

    let matcher = Matcher::new(&cli)?;
    cache::open(cli.cache);
    let implicit_root = cli.paths.is_empty();
    let search_stdin = implicit_root && !cli.used_stdin_patterns && cli::stdin_is_readable();
    if search_stdin {
        let with_filename = cli.with_filename.unwrap_or(false);
        let printer = Printer {
            line_number: cli.line_number,
            with_filename,
            quiet: cli.quiet,
        };
        let matched = search_stdin_input(&matcher, &cli, &printer, run_start)?;
        cache::flush();
        return Ok(if matched {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }

    let paths = if implicit_root {
        vec![".".to_string()]
    } else {
        cli.paths.clone()
    };
    let search_roots_are_dirs = paths.iter().any(|p| std::path::Path::new(p).is_dir());
    let rich = cli.needs_rich_search();
    let fused = !rich
        && cli.threads > 1
        && !cli.sort.is_path()
        && !cli.sort.is_time()
        && search_roots_are_dirs
        && cli.max_depth.is_none()
        && !cli.follow
        && !cli.one_file_system;
    let sorted_fused = !rich
        && cli.threads > 1
        && cli.sort.is_path()
        && search_roots_are_dirs
        && cli.max_depth.is_none()
        && !cli.follow
        && !cli.one_file_system;
    let seq_fused = !rich
        && cli.threads == 1
        && !cli.sort.is_path()
        && !cli.sort.is_time()
        && search_roots_are_dirs
        && cli.max_depth.is_none()
        && !cli.follow
        && !cli.one_file_system;
    let files = if fused || sorted_fused || seq_fused {
        Vec::new()
    } else {
        collect_files(&paths, &cli)?
    };
    if !fused && !sorted_fused && !seq_fused && files.is_empty() {
        cache::flush();
        return Ok(ExitCode::from(1));
    }

    let with_filename = cli.with_filename.unwrap_or_else(|| {
        search_roots_are_dirs || files.len() > 1 || paths.len() > 1
    });
    let printer = Printer {
        line_number: cli.line_number,
        with_filename,
        quiet: cli.quiet,
    };

    let matched = if rich {
        let files = if files.is_empty() {
            collect_files(&paths, &cli)?
        } else {
            files
        };
        search_rich_files(&files, &matcher, &cli, with_filename, run_start)?
    } else if fused {
        search_fused(&paths, &matcher, &cli, &printer)?
    } else if sorted_fused {
        search_sorted_walk(&paths, &matcher, &cli, &printer)?
    } else if seq_fused {
        search_walk_seq(&paths, &matcher, &cli, &printer)?
    } else if files.len() == 1 {
        search_single(&files[0], &matcher, &cli, &printer)?
    } else if cli.threads == 1 {
        search_sequential(&files, &matcher, &cli, &printer)?
    } else if cli.sort.is_path() {
        search_sorted_fused(&files, &matcher, &cli, &printer)?
    } else {
        search_parallel(&files, &matcher, &cli, &printer)?
    };

    cache::flush();
    Ok(if matched {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn search_single(
    file: &SearchPath,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let needles = if cli.cache {
        cache::required_needles(matcher)
    } else {
        Vec::new()
    };
    if cli.cache && cache::can_skip(&file.fs_path, &needles) {
        return Ok(false);
    }
    if !cli.cache
        && !mmap_always()
        && !cli.text
        && !cli.null_data
        && !cli.needs_rich_search()
        && matches!(cli.mode, Mode::Count | Mode::Lines | Mode::FilesWithMatches)
    {
        if let Ok(meta) = std::fs::metadata(&file.fs_path) {
            if meta.len() >= 2 * 1024 * 1024 {
                let counted = if cli.mode == Mode::Count {
                    Some(
                        count_path_parallel_checked(&file.fs_path, matcher, cli.threads)
                            .map_err(|e| format!("{}: {e}", file.display))?,
                    )
                } else {
                    None
                };
                let (binary, bom) = if counted.is_some() {
                    let (_, binary) = counted.as_ref().unwrap();
                    (*binary, false)
                } else {
                    search::peek_prefix_flags(&file.fs_path)
                        .map_err(|e| format!("{}: {e}", file.display))?
                };
                if binary && file.walked && !cli.binary && !bom {
                    return Ok(false);
                }
                if !binary && !bom {
                    let mut out = OutBuf::new();
                    out.set_line_buffered(cli.line_buffered);
                    let stats = if let Some((stats, _)) = counted {
                        stats
                    } else {
                        search_path_stream(
                            &file.fs_path,
                            matcher,
                            cli.mode,
                            printer.line_number,
                            printer.with_filename,
                            &file.display,
                            &mut out,
                        )
                        .map_err(|e| format!("{}: {e}", file.display))?
                    };
                    if stats.matched && !printer.quiet {
                        if cli.mode == Mode::Count {
                            out.write_count(printer.with_filename, &file.display, stats.count);
                        } else if cli.mode == Mode::FilesWithMatches {
                            out.write_path_line(&file.display);
                        }
                        let stdout = io::stdout();
                        let mut lock = stdout.lock();
                        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
                    }
                    return Ok(stats.matched);
                }
            }
        }
    }
    let bytes = read_file(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
    let decoded = crate::encoding::decode_bom(bytes.as_slice());
    let data = decoded.as_deref().unwrap_or(bytes.as_slice());
    if cli.cache {
        cache::record(&file.fs_path, &needles, data);
        if !needles.is_empty() && needles.iter().all(|n| memchr::memmem::find(data, n).is_none()) {
            return Ok(false);
        }
    }
    let binary = looks_binary(data) && !cli.text && !cli.null_data;
    if binary && file.walked && !cli.binary {
        return Ok(false);
    }
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    let line_mode = cli.mode == Mode::Lines && !binary;
    let stats = if cli.mode == Mode::Count && cli.threads > 1 && !binary {
        count_buf_parallel(data, matcher, cli.threads)
    } else {
        search_buf(
            data,
            matcher,
            if line_mode { Mode::Lines } else if cli.mode == Mode::Lines { Mode::Count } else { cli.mode },
            printer.line_number,
            printer.with_filename,
            &file.display,
            &mut out,
        )
    };
    if stats.matched && !printer.quiet {
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        if binary && cli.mode == Mode::Lines {
            write_binary_notice(&mut out, printer.with_filename, &file.display, data);
        } else if cli.mode == Mode::Count {
            out.write_count(printer.with_filename, &file.display, stats.count);
        } else if cli.mode == Mode::FilesWithMatches {
            out.write_path_line(&file.display);
        }
        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    }
    Ok(stats.matched)
}

fn search_walk_seq(
    paths: &[String],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    let mut matched = false;
    let mut file_display = String::with_capacity(256);
    for raw in paths {
        let path = std::path::Path::new(raw);
        let meta = std::fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if walk::file_allowed(path, raw, cli) {
                let file = SearchPath {
                    fs_path: path.to_path_buf(),
                    display: walk::display_path(raw),
                    walked: false,
                };
                if search_one_into(&file, matcher, cli, printer, &mut out)? {
                    matched = true;
                }
                out.maybe_flush(&mut lock).map_err(|e| e.to_string())?;
            }
        } else if meta.is_dir() {
            if walk_search_seq_dir(
                path,
                &walk::display_path(raw),
                matcher,
                cli,
                printer,
                &mut out,
                &mut lock,
                &mut file_display,
            )? {
                matched = true;
            }
        } else {
            return Err(format!("{raw}: not a file or directory"));
        }
    }
    out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    Ok(matched)
}

fn walk_search_seq_dir<W: std::io::Write>(
    dir: &std::path::Path,
    display: &str,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
    lock: &mut W,
    file_display: &mut String,
) -> Result<bool, String> {
    let mut matched = false;
    let (dir_file, entries) = walk::list_children_open(dir)?;
    let plain = cli.ignore_files.is_empty()
        && (cli.no_ignore || ignore::directory_has_no_ignore_rules(dir, cli));
    for entry in entries {
        let name = entry.name;
        let name_str = name.to_string_lossy();
        let hidden = name_str.starts_with('.');
        if plain {
            if !cli.hidden && hidden {
                continue;
            }
        } else if ignore::skip_walk_entry_hidden(dir, &name, entry.is_dir, cli, hidden) {
            continue;
        }
        if entry.is_dir {
            if walk_search_seq_dir(
                &dir.join(&name),
                &walk::child_display(display, &name_str),
                matcher,
                cli,
                printer,
                out,
                lock,
                file_display,
            )? {
                matched = true;
            }
        } else if entry.is_file {
            if file_passes_filters(dir, &name, display, &name_str, cli, file_display) {
                let hit = if let Some(dir_file) = dir_file.as_ref() {
                    search_at_into(
                        dir_file,
                        dir,
                        &name,
                        file_display,
                        matcher,
                        cli,
                        printer,
                        out,
                    )?
                } else {
                    let file = SearchPath {
                        fs_path: dir.join(&name),
                        display: file_display.clone(),
                        walked: true,
                    };
                    search_one_into(&file, matcher, cli, printer, out)?
                };
                if hit {
                    matched = true;
                }
                out.maybe_flush(lock).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(matched)
}

fn search_sequential(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    let mut matched = false;
    for file in files {
        if search_one_into(file, matcher, cli, printer, &mut out)? {
            matched = true;
        }
        out.maybe_flush(&mut lock).map_err(|e| e.to_string())?;
    }
    out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    Ok(matched)
}

fn file_passes_filters(
    dir: &std::path::Path,
    name: &std::ffi::OsStr,
    display: &str,
    name_str: &str,
    cli: &Cli,
    file_display: &mut String,
) -> bool {
    if cli.globs.is_empty() && cli.types.is_empty() && cli.types_not.is_empty() && cli.max_filesize.is_none()
    {
        walk::fill_child_display(file_display, display, name_str);
        return true;
    }
    walk::fill_child_display(file_display, display, name_str);
    walk::file_allowed(&dir.join(name), file_display, cli)
}

fn search_fused(
    paths: &[String],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let n = cli.threads.max(1);
    let matched = Arc::new(AtomicBool::new(false));
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let queue: Arc<Mutex<std::collections::VecDeque<WalkJob>>> =
        Arc::new(Mutex::new(std::collections::VecDeque::new()));
    let wait_mu = Arc::new(Mutex::new(()));
    let cv = Arc::new(std::sync::Condvar::new());
    let pending = Arc::new(AtomicUsize::new(0));
    let mut explicit_files = Vec::new();

    for raw in paths {
        let path = std::path::Path::new(raw);
        let meta = std::fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if walk::file_allowed(path, raw, cli) {
                explicit_files.push(SearchPath {
                    fs_path: path.to_path_buf(),
                    display: walk::display_path(raw),
                    walked: false,
                });
            }
        } else if meta.is_dir() {
            queue
                .lock()
                .map_err(|e| e.to_string())?
                .push_back(WalkJob::Dir {
                    path: path.to_path_buf(),
                    display: walk::display_path(raw),
                });
            pending.fetch_add(1, Ordering::Relaxed);
        }
    }

    let matcher = matcher.clone();
    let printer = printer.clone();
    let cli = cli.clone();
    let mut handles = Vec::new();
    // Keep the process at `n` threads: the caller searches too, instead of
    // sitting idle while `n` extra workers run.
    let spawned = n.saturating_sub(1);
    for _worker in 0..spawned {
        let matched = Arc::clone(&matched);
        let stdout = Arc::clone(&stdout);
        let queue = Arc::clone(&queue);
        let wait_mu = Arc::clone(&wait_mu);
        let cv = Arc::clone(&cv);
        let pending = Arc::clone(&pending);
        let matcher = matcher.clone();
        let printer = printer.clone();
        let cli = cli.clone();
        handles.push(thread::spawn(move || {
            fused_worker(
                matched, stdout, queue, wait_mu, cv, pending, matcher, printer, cli,
            )
        }));
    }

    let mut explicit_hit = false;
    if !explicit_files.is_empty() {
        explicit_hit = search_parallel(&explicit_files, &matcher, &cli, &printer)?;
    }
    fused_worker(
        Arc::clone(&matched),
        Arc::clone(&stdout),
        Arc::clone(&queue),
        Arc::clone(&wait_mu),
        Arc::clone(&cv),
        Arc::clone(&pending),
        matcher.clone(),
        printer.clone(),
        cli.clone(),
    )?;
    for handle in handles {
        handle.join().map_err(|_| "worker panicked".to_string())??;
    }
    let mut lock = stdout.lock().map_err(|e| e.to_string())?;
    lock.flush().map_err(|e| e.to_string())?;
    Ok(matched.load(Ordering::Relaxed) || explicit_hit)
}

fn fused_worker(
    matched: Arc<AtomicBool>,
    stdout: Arc<Mutex<io::Stdout>>,
    queue: Arc<Mutex<std::collections::VecDeque<WalkJob>>>,
    wait_mu: Arc<Mutex<()>>,
    cv: Arc<std::sync::Condvar>,
    pending: Arc<AtomicUsize>,
    matcher: Matcher,
    printer: Printer,
    cli: Cli,
) -> Result<(), String> {
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    let mut file_display = String::with_capacity(256);
    loop {
        if printer.quiet && matched.load(Ordering::Relaxed) {
            let _guard = wait_mu.lock().map_err(|e| e.to_string())?;
            cv.notify_all();
            break;
        }
        let job = take_shared_job(&queue, &pending, &wait_mu, &cv)?;
        let Some(job) = job else {
            break;
        };
        match job {
            WalkJob::Files { dir, display, names } => {
                let dir_file = std::fs::File::open(&dir).ok();
                for name in names {
                    let name_str = name.to_string_lossy();
                    if !file_passes_filters(&dir, &name, &display, &name_str, &cli, &mut file_display) {
                        continue;
                    }
                    let hit = search_listed_file(
                        dir_file.as_ref(),
                        &dir,
                        &name,
                        &file_display,
                        &matcher,
                        &cli,
                        &printer,
                        &mut out,
                    )?;
                    if hit {
                        matched.store(true, Ordering::Relaxed);
                        if !printer.quiet && out.as_slice().len() >= 256 * 1024 {
                            let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                            out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
                        }
                    }
                }
            }
            WalkJob::Dir { path: dir, display } => {
        let (dir_file, entries) = walk::list_children_open(&dir)?;
        let plain = cli.ignore_files.is_empty()
            && (cli.no_ignore || ignore::directory_has_no_ignore_rules(&dir, &cli));
        let mut kids = Vec::new();
        let mut files = Vec::new();
        for entry in entries {
            let name = entry.name;
            let name_str = name.to_string_lossy();
            let hidden = name_str.starts_with('.');
            if plain {
                if !cli.hidden && hidden {
                    continue;
                }
            } else if ignore::skip_walk_entry_hidden(&dir, &name, entry.is_dir, &cli, hidden) {
                continue;
            }
            if entry.is_dir {
                kids.push(WalkJob::Dir {
                    path: dir.join(&name),
                    display: walk::child_display(&display, &name_str),
                });
                pending.fetch_add(1, Ordering::Relaxed);
            } else if entry.is_file
                && file_passes_filters(&dir, &name, &display, &name_str, &cli, &mut file_display)
            {
                files.push(name);
            }
        }
        // Large directories are split so idle workers can take the tail
        // instead of waiting on one worker to finish every file.
        let donate_after = files.len();
        for name in files.iter().take(donate_after) {
            let name_str = name.to_string_lossy();
            let _ = file_passes_filters(&dir, name, &display, &name_str, &cli, &mut file_display);
            let hit = search_listed_file(
                dir_file.as_ref(),
                &dir,
                name,
                &file_display,
                &matcher,
                &cli,
                &printer,
                &mut out,
            )?;
            if hit {
                matched.store(true, Ordering::Relaxed);
                if !printer.quiet && out.as_slice().len() >= 256 * 1024 {
                    let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                    out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
                }
            }
        }
        if files.len() > donate_after {
            for chunk in files[donate_after..].chunks(16) {
                kids.push(WalkJob::Files {
                    dir: dir.clone(),
                    display: display.clone(),
                    names: chunk.to_vec(),
                });
                pending.fetch_add(1, Ordering::Relaxed);
            }
        }
        if !kids.is_empty() {
            {
                let mut queued = queue.lock().map_err(|e| e.to_string())?;
                queued.extend(kids);
            }
            let _guard = wait_mu.lock().map_err(|e| e.to_string())?;
            cv.notify_all();
        }
            }
        }
        if pending.fetch_sub(1, Ordering::Relaxed) == 1 {
            let _guard = wait_mu.lock().map_err(|e| e.to_string())?;
            cv.notify_all();
        }
    }
    if !printer.quiet && !out.is_empty() {
        let mut lock = stdout.lock().map_err(|e| e.to_string())?;
        out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
    }
    Ok(())
}

enum WalkJob {
    Dir {
        path: std::path::PathBuf,
        display: String,
    },
    Files {
        dir: std::path::PathBuf,
        display: String,
        names: Vec<std::ffi::OsString>,
    },
}

fn search_listed_file(
    dir_file: Option<&std::fs::File>,
    dir: &std::path::Path,
    name: &std::ffi::OsStr,
    display: &str,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    if let Some(dir_file) = dir_file {
        search_at_into(dir_file, dir, name, display, matcher, cli, printer, out)
    } else {
        let file = SearchPath {
            fs_path: dir.join(name),
            display: display.to_string(),
            walked: true,
        };
        search_one_into(&file, matcher, cli, printer, out)
    }
}

fn take_shared_job(
    queue: &Mutex<std::collections::VecDeque<WalkJob>>,
    pending: &AtomicUsize,
    wait_mu: &Mutex<()>,
    cv: &std::sync::Condvar,
) -> Result<Option<WalkJob>, String> {
    loop {
        if let Some(job) = queue.lock().map_err(|e| e.to_string())?.pop_front() {
            return Ok(Some(job));
        }
        if pending.load(Ordering::Relaxed) == 0 {
            return Ok(None);
        }
        let guard = wait_mu.lock().map_err(|e| e.to_string())?;
        if pending.load(Ordering::Relaxed) == 0 {
            return Ok(None);
        }
        if !queue.lock().map_err(|e| e.to_string())?.is_empty() {
            drop(guard);
            continue;
        }
        let _ = cv
            .wait_timeout(guard, std::time::Duration::from_millis(1))
            .map_err(|e| e.to_string())?;
    }
}

fn search_parallel(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let n = cli.threads.max(1).min(files.len());
    let next = Arc::new(AtomicUsize::new(0));
    let matched = Arc::new(AtomicBool::new(false));
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let matcher = matcher.clone();
    let printer = printer.clone();
    let cli = cli.clone();
    let files: Arc<[SearchPath]> = Arc::from(files.to_vec());

    let mut handles = Vec::with_capacity(n);
    for _ in 0..n {
        let next = Arc::clone(&next);
        let matched = Arc::clone(&matched);
        let stdout = Arc::clone(&stdout);
        let matcher = matcher.clone();
        let printer = printer.clone();
        let cli = cli.clone();
        let files = Arc::clone(&files);
        handles.push(thread::spawn(move || -> Result<(), String> {
            let mut out = OutBuf::new();
            out.set_line_buffered(cli.line_buffered);
            loop {
                if printer.quiet && matched.load(Ordering::Relaxed) {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= files.len() {
                    break;
                }
                if search_one_into(&files[i], &matcher, &cli, &printer, &mut out)? {
                    matched.store(true, Ordering::Relaxed);
                    if !printer.quiet && out.as_slice().len() >= 256 * 1024 {
                        let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                        out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
                    }
                }
            }
            if !printer.quiet && !out.is_empty() {
                let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
            }
            Ok(())
        }));
    }
    for handle in handles {
        handle.join().map_err(|_| "worker panicked".to_string())??;
    }
    let mut lock = stdout.lock().map_err(|e| e.to_string())?;
    lock.flush().map_err(|e| e.to_string())?;
    Ok(matched.load(Ordering::Relaxed))
}

struct ReorderSink {
    slots: Mutex<Vec<Option<Vec<u8>>>>,
    next_emit: AtomicUsize,
    emit_gate: Mutex<()>,
}

impl ReorderSink {
    fn new() -> Self {
        Self {
            slots: Mutex::new(Vec::new()),
            next_emit: AtomicUsize::new(0),
            emit_gate: Mutex::new(()),
        }
    }

    fn alloc_seq(&self) -> usize {
        let mut slots = self.slots.lock().unwrap();
        let seq = slots.len();
        slots.push(None);
        seq
    }

    fn publish<W: Write>(&self, seq: usize, buf: Vec<u8>, quiet: bool, stdout: &Mutex<W>) {
        {
            let mut slots = self.slots.lock().unwrap();
            slots[seq] = Some(buf);
        }
        // Collect and write under one gate so two workers cannot emit later
        // sequence numbers before an earlier ready chunk reaches stdout.
        let _gate = self.emit_gate.lock().unwrap();
        let mut ready = Vec::new();
        {
            let mut slots = self.slots.lock().unwrap();
            let mut emit = self.next_emit.load(Ordering::Relaxed);
            while emit < slots.len() {
                match slots[emit].take() {
                    Some(chunk) => {
                        ready.push(chunk);
                        emit += 1;
                    }
                    None => break,
                }
            }
            self.next_emit.store(emit, Ordering::Relaxed);
        }
        if quiet || ready.iter().all(|chunk| chunk.is_empty()) {
            return;
        }
        let mut lock = stdout.lock().unwrap();
        for chunk in ready {
            if !chunk.is_empty() {
                let _ = lock.write_all(&chunk);
            }
        }
    }
}

enum SortItem {
    File(SearchPath),
    Dir {
        path: std::path::PathBuf,
        display: String,
    },
}

fn list_sort_items(
    dir: &std::path::Path,
    display: &str,
    cli: &Cli,
) -> Result<Vec<SortItem>, String> {
    let mut items = Vec::new();
    for entry in walk::list_dir_sorted(dir, cli)? {
        let name_str = entry.name.to_string_lossy();
        let child_display = walk::child_display(display, &name_str);
        let path = dir.join(&entry.name);
        if entry.is_dir {
            items.push(SortItem::Dir {
                path,
                display: child_display,
            });
        } else if entry.is_file && walk::file_allowed(&path, &child_display, cli) {
            items.push(SortItem::File(SearchPath {
                fs_path: path,
                display: child_display,
                walked: true,
            }));
        }
    }
    Ok(items)
}

fn expand_sort_frontier(items: Vec<SortItem>, cli: &Cli, target: usize) -> Result<Vec<SortItem>, String> {
    let mut frontier = items;
    while frontier.len() < target && frontier.iter().any(|item| matches!(item, SortItem::Dir { .. }))
    {
        let mut next = Vec::with_capacity(frontier.len() * 2);
        for item in frontier {
            match item {
                SortItem::File(file) => next.push(SortItem::File(file)),
                SortItem::Dir { path, display } => {
                    next.extend(list_sort_items(&path, &display, cli)?);
                }
            }
        }
        frontier = next;
    }
    Ok(frontier)
}

fn search_sorted_subtree(
    dir: &std::path::Path,
    display: &str,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    let mut matched = false;
    let dir_file = std::fs::File::open(dir).ok();
    for entry in walk::list_dir_sorted(dir, cli)? {
        let name_str = entry.name.to_string_lossy();
        let child_display = walk::child_display(display, &name_str);
        if entry.is_dir {
            if search_sorted_subtree(&dir.join(&entry.name), &child_display, matcher, cli, printer, out)?
            {
                matched = true;
            }
        } else if entry.is_file
            && walk::file_allowed(&dir.join(&entry.name), &child_display, cli)
        {
            let hit = if let Some(dir_file) = dir_file.as_ref() {
                search_at_into(
                    dir_file,
                    dir,
                    &entry.name,
                    &child_display,
                    matcher,
                    cli,
                    printer,
                    out,
                )?
            } else {
                let file = SearchPath {
                    fs_path: dir.join(&entry.name),
                    display: child_display,
                    walked: true,
                };
                search_one_into(&file, matcher, cli, printer, out)?
            };
            if hit {
                matched = true;
            }
        }
    }
    Ok(matched)
}

fn search_sorted_walk(
    paths: &[String],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let n = cli.threads.max(1);
    let mut frontier = Vec::new();
    for raw in paths {
        let path = std::path::Path::new(raw);
        let meta = std::fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if walk::file_allowed(path, raw, cli) {
                frontier.push(SortItem::File(SearchPath {
                    fs_path: path.to_path_buf(),
                    display: walk::display_path(raw),
                    walked: false,
                }));
            }
        } else if meta.is_dir() {
            frontier.extend(list_sort_items(path, &walk::display_path(raw), cli)?);
        } else {
            return Err(format!("{raw}: not a file or directory"));
        }
    }
    let frontier = expand_sort_frontier(frontier, cli, n.saturating_mul(8))?;
    if frontier.is_empty() {
        return Ok(false);
    }

    let sink = ReorderSink::new();
    for _ in 0..frontier.len() {
        sink.alloc_seq();
    }

    let matched = AtomicBool::new(false);
    let next = AtomicUsize::new(0);
    let worker_err = Mutex::new(None::<String>);
    let stdout = Mutex::new(io::BufWriter::with_capacity(64 * 1024, io::stdout()));
    let workers = n.min(frontier.len());

    thread::scope(|scope| {
        for _ in 0..workers.saturating_sub(1) {
            scope.spawn(|| {
                sorted_worker(
                    &frontier, matcher, cli, printer, &matched, &next, &worker_err, &sink, &stdout,
                );
            });
        }
        sorted_worker(
            &frontier, matcher, cli, printer, &matched, &next, &worker_err, &sink, &stdout,
        );
    });

    if let Some(err) = worker_err.into_inner().unwrap() {
        return Err(err);
    }
    if !printer.quiet {
        let mut lock = stdout.lock().map_err(|e| e.to_string())?;
        lock.flush().map_err(|e| e.to_string())?;
    }
    Ok(matched.load(Ordering::Relaxed))
}

fn sorted_worker(
    frontier: &[SortItem],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    matched: &AtomicBool,
    next: &AtomicUsize,
    worker_err: &Mutex<Option<String>>,
    sink: &ReorderSink,
    stdout: &Mutex<io::BufWriter<io::Stdout>>,
) {
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    loop {
        if printer.quiet && matched.load(Ordering::Relaxed) {
            break;
        }
        let seq = next.fetch_add(1, Ordering::Relaxed);
        if seq >= frontier.len() {
            break;
        }
        let _ = out.take();
        let result = match &frontier[seq] {
            SortItem::File(file) => search_one_into(file, matcher, cli, printer, &mut out),
            SortItem::Dir { path, display } => {
                search_sorted_subtree(path, display, matcher, cli, printer, &mut out)
            }
        };
        match result {
            Ok(hit) => {
                if hit {
                    matched.store(true, Ordering::Relaxed);
                }
            }
            Err(err) => {
                let mut slot = worker_err.lock().unwrap();
                if slot.is_none() {
                    *slot = Some(err);
                }
            }
        }
        sink.publish(seq, out.take(), printer.quiet, stdout);
    }
}

fn search_sorted_fused(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    if files.is_empty() {
        return Ok(false);
    }
    let n = cli.threads.max(1).min(files.len());
    let next_emit = AtomicUsize::new(0);
    let next_job = AtomicUsize::new(0);
    let matched = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<Vec<u8>>>> = (0..files.len()).map(|_| Mutex::new(None)).collect();
    let stdout = Mutex::new(io::BufWriter::with_capacity(64 * 1024, io::stdout()));

    thread::scope(|scope| {
        for _ in 0..n {
            scope.spawn(|| {
                let mut out = OutBuf::new();
                out.set_line_buffered(cli.line_buffered);
                loop {
                    let i = next_job.fetch_add(1, Ordering::Relaxed);
                    if i >= files.len() {
                        break;
                    }
                    let _ = out.take();
                    let hit =
                        search_one_into(&files[i], matcher, cli, printer, &mut out).unwrap_or(false);
                    if hit {
                        matched.store(true, Ordering::Relaxed);
                    }
                    *slots[i].lock().unwrap() = Some(out.take());
                    if !printer.quiet {
                        loop {
                            let e = next_emit.load(Ordering::Relaxed);
                            if e >= files.len() {
                                break;
                            }
                            let mut ready = slots[e].lock().unwrap();
                            if ready.is_none() {
                                break;
                            }
                            if next_emit
                                .compare_exchange(e, e + 1, Ordering::Relaxed, Ordering::Relaxed)
                                .is_ok()
                            {
                                let buf = ready.take().unwrap();
                                drop(ready);
                                if !buf.is_empty() {
                                    let mut lock = stdout.lock().unwrap();
                                    let _ = lock.write_all(&buf);
                                }
                            } else {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });

    if !printer.quiet {
        // Drain any slots the CAS loop missed after workers finished.
        let mut e = next_emit.load(Ordering::Relaxed);
        while e < files.len() {
            if let Some(buf) = slots[e].lock().unwrap().take() {
                if !buf.is_empty() {
                    let mut lock = stdout.lock().map_err(|err| err.to_string())?;
                    lock.write_all(&buf).map_err(|err| err.to_string())?;
                }
                e += 1;
            } else {
                break;
            }
        }
        let mut lock = stdout.lock().map_err(|e| e.to_string())?;
        lock.flush().map_err(|e| e.to_string())?;
    }
    Ok(matched.load(Ordering::Relaxed))
}

fn search_one_into(
    file: &SearchPath,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    let needles = if cli.cache {
        cache::required_needles(matcher)
    } else {
        Vec::new()
    };
    if cli.cache && cache::can_skip(&file.fs_path, &needles) {
        return Ok(false);
    }
    with_file_bytes(&file.fs_path, |data| {
        let decoded = crate::encoding::decode_bom(data);
        let data = decoded.as_deref().unwrap_or(data);
        if cli.cache {
            cache::record(&file.fs_path, &needles, data);
            if !needles.is_empty() && needles.iter().all(|n| memchr::memmem::find(data, n).is_none())
            {
                return Ok(false);
            }
        }
        search_loaded(data, &file.display, file.walked, matcher, cli, printer, out)
    })
    .map_err(|e| format!("{}: {e}", file.display))?
}

fn search_at_into(
    dir_file: &std::fs::File,
    dir_path: &std::path::Path,
    name: &std::ffi::OsStr,
    display: &str,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    let path = if cli.cache {
        dir_path.join(name)
    } else {
        std::path::PathBuf::new()
    };
    let needles = if cli.cache {
        cache::required_needles(matcher)
    } else {
        Vec::new()
    };
    if cli.cache && cache::can_skip(&path, &needles) {
        return Ok(false);
    }
    #[cfg(unix)]
    let loaded = with_file_at(dir_file, name, |data| {
        if cli.cache {
            cache::record(&path, &needles, data);
            if !needles.is_empty() && needles.iter().all(|n| memchr::memmem::find(data, n).is_none())
            {
                return Ok(false);
            }
        }
        if let Some(decoded) = crate::encoding::decode_bom(data) {
            search_loaded(&decoded, display, true, matcher, cli, printer, out)
        } else {
            search_loaded(data, display, true, matcher, cli, printer, out)
        }
    });
    #[cfg(not(unix))]
    let loaded = with_file_at(dir_path, name, |data| {
        if cli.cache {
            cache::record(&path, &needles, data);
            if !needles.is_empty() && needles.iter().all(|n| memchr::memmem::find(data, n).is_none())
            {
                return Ok(false);
            }
        }
        if let Some(decoded) = crate::encoding::decode_bom(data) {
            search_loaded(&decoded, display, true, matcher, cli, printer, out)
        } else {
            search_loaded(data, display, true, matcher, cli, printer, out)
        }
    });
    let _ = (dir_file, dir_path);
    loaded.map_err(|e| format!("{display}: {e}"))?
}

fn search_loaded(
    data: &[u8],
    display: &str,
    walked: bool,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    // A walked text miss does not need a binary scan. Only files that contain
    // the literal have to be checked before any match is printed.
    if walked && !cli.binary && !cli.text && !cli.null_data {
        if let Some(needle) = matcher.literal() {
            let probe = crate::literal::make_lit_probe(needle);
            if crate::literal::find_lit(data, 0, needle, probe) >= data.len() {
                return Ok(false);
            }
        }
    }
    let binary = looks_binary(data) && !cli.text && !cli.null_data;
    if binary && walked && !cli.binary {
        return Ok(false);
    }
    let line_mode = cli.mode == Mode::Lines && !binary;
    let stats = search_buf(
        data,
        matcher,
        if line_mode {
            Mode::Lines
        } else if cli.mode == Mode::Lines {
            Mode::Count
        } else {
            cli.mode
        },
        printer.line_number,
        printer.with_filename,
        display,
        out,
    );
    if stats.matched && !printer.quiet {
        if binary && cli.mode == Mode::Lines {
            write_binary_notice(out, printer.with_filename, display, data);
        } else {
            match cli.mode {
                Mode::Count | Mode::CountMatches => {
                    out.write_count(printer.with_filename, display, stats.count)
                }
                Mode::FilesWithMatches | Mode::FilesWithoutMatch | Mode::Files => {
                    out.write_path_line(display)
                }
                Mode::Lines => {}
            }
        }
    }
    Ok(stats.matched)
}

fn write_binary_notice(out: &mut OutBuf, with_filename: bool, path: &str, data: &[u8]) {
    let at = memchr::memchr(0, data).unwrap_or(0);
    if with_filename {
        out.extend(path.as_bytes());
        out.extend(b": ");
    }
    out.extend(b"binary file matches (found \"\\0\" byte around offset ");
    out.extend(at.to_string().as_bytes());
    out.extend(b")\n");
}

fn apply_path_sep(path: &str, cli: &Cli) -> String {
    if let Some(sep) = cli.path_separator {
        path.replace(['/', '\\'], &(sep as char).to_string())
    } else {
        path.to_string()
    }
}

fn decode_for_search(
    path: &std::path::Path,
    data: &[u8],
    cli: &Cli,
    walked: bool,
) -> Result<Vec<u8>, String> {
    let mut owned = data.to_vec();
    if cli.search_zip && zip::has_compression_magic(data.get(..8).unwrap_or(data)) {
        owned = zip::decompress_bytes(path, data)?;
    }
    let _ = walked;
    if cli.encoding != crate::cli::Encoding::Auto && cli.encoding != crate::cli::Encoding::None {
        owned = encoding::decode(&owned, cli.encoding);
    } else if cli.encoding == crate::cli::Encoding::Auto {
        owned = encoding::decode(&owned, cli.encoding);
    }
    Ok(owned)
}

fn search_stdin_input(
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    run_start: std::time::Instant,
) -> Result<bool, String> {
    let mut data = Vec::new();
    io::Read::read_to_end(&mut io::stdin(), &mut data).map_err(|e| format!("<stdin>: {e}"))?;
    data = decode_for_search(std::path::Path::new("<stdin>"), &data, cli, false)?;
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    let hit = if cli.needs_rich_search() {
        let mut stats = rich::RunStats::default();
        let matched = rich::search_rich(
            &data,
            matcher,
            cli,
            printer.with_filename,
            "<stdin>",
            true,
            &mut out,
            &mut stats,
        );
        if rich::json_summary_wanted(cli) {
            rich::write_json_summary(&mut out, &stats, rich::elapsed_ns_since(run_start));
        } else if cli.stats {
            rich::write_stats(&mut out, &stats, rich::elapsed_ns_since(run_start));
        }
        matched
    } else {
        let stats = search_buf(
            &data,
            matcher,
            cli.mode,
            printer.line_number,
            printer.with_filename,
            "<stdin>",
            &mut out,
        );
        if stats.matched && !printer.quiet {
            match cli.mode {
                Mode::Count | Mode::CountMatches => {
                    out.write_count(printer.with_filename, "<stdin>", stats.count)
                }
                Mode::FilesWithMatches | Mode::FilesWithoutMatch | Mode::Files => {
                    out.write_path_line("<stdin>")
                }
                Mode::Lines => {}
            }
        }
        stats.matched
    };
    if !printer.quiet || cli.stats || cli.json {
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    }
    Ok(hit)
}

fn search_rich_files(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
    run_start: std::time::Instant,
) -> Result<bool, String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let mut out = OutBuf::new();
    out.set_line_buffered(cli.line_buffered);
    let mut stats = rich::RunStats::default();
    let mut matched = false;
    for file in files {
        let mut owned = Vec::new();
        if file.display == "<stdin>" || file.fs_path.as_os_str() == "-" {
            io::Read::read_to_end(&mut io::stdin(), &mut owned)
                .map_err(|e| format!("<stdin>: {e}"))?;
        } else if cli.search_zip && zip::looks_compressed(&file.fs_path, &[]) {
            zip::stream_decoded(&file.fs_path, file.walked, |chunk| {
                owned.extend_from_slice(chunk);
                Ok(())
            })?;
        } else {
            let needles = if cli.cache {
                cache::required_needles(matcher)
            } else {
                Vec::new()
            };
            if cli.cache && cache::can_skip(&file.fs_path, &needles) {
                continue;
            }
            owned = std::fs::read(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
            if cli.cache {
                cache::record(&file.fs_path, &needles, &owned);
            }
        }
        let search_bytes = decode_for_search(&file.fs_path, &owned, cli, file.walked)?;
        let before = out.as_slice().len();
        if rich::search_rich(
            &search_bytes,
            matcher,
            cli,
            with_filename,
            &file.display,
            !file.walked,
            &mut out,
            &mut stats,
        ) {
            matched = true;
        }
        if cli.heading == Some(true) && before > 0 && out.as_slice().len() > before {
            out.buf_mut().insert(before, b'\n');
        }
    }
    if rich::json_summary_wanted(cli) {
        rich::write_json_summary(&mut out, &stats, rich::elapsed_ns_since(run_start));
    } else if cli.stats {
        rich::write_stats(&mut out, &stats, rich::elapsed_ns_since(run_start));
    }
    if !cli.quiet || cli.stats || cli.json {
        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    }
    Ok(matched
        || (cli.mode == Mode::FilesWithoutMatch && stats.files_searched > stats.files_matched))
}
