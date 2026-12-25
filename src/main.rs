mod cli;
mod fileio;
mod matcher;
mod output;
mod search;
mod walk;

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cli::{Cli, Mode, SortMode};
use fileio::{looks_binary, read_file, with_file_bytes};
use matcher::Matcher;
use output::{OutBuf, Printer};
use search::{count_buf_parallel, search_buf};
use walk::{collect_files, SearchPath};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            let _ = writeln!(io::stderr(), "bgrep-rs: {err}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let cli = Cli::parse(std::env::args().skip(1))?;
    if cli.help {
        print!("{}", cli::HELP);
        return Ok(ExitCode::SUCCESS);
    }
    if cli.version {
        println!("bgrep-rs {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }

    let matcher = Matcher::new(&cli)?;
    let paths = if cli.paths.is_empty() {
        vec![".".to_string()]
    } else {
        cli.paths.clone()
    };
    let search_roots_are_dirs = paths.iter().any(|p| std::path::Path::new(p).is_dir());
    let fused = cli.threads > 1 && cli.sort != SortMode::Path && search_roots_are_dirs;
    let sorted_fused = cli.threads > 1 && cli.sort == SortMode::Path && search_roots_are_dirs;
    let files = if fused || sorted_fused {
        Vec::new()
    } else {
        collect_files(&paths, &cli)?
    };
    if !fused && !sorted_fused && files.is_empty() {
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

    let matched = if fused {
        search_fused(&paths, &matcher, &cli, &printer)?
    } else if sorted_fused {
        let files = collect_files(&paths, &cli)?;
        if files.is_empty() {
            return Ok(ExitCode::from(1));
        }
        search_sorted_fused(&files, &matcher, &cli, &printer)?
    } else if files.len() == 1 {
        search_single(&files[0], &matcher, &cli, &printer)?
    } else if cli.threads == 1 {
        search_sequential(&files, &matcher, &cli, &printer)?
    } else if cli.sort == SortMode::Path {
        search_sorted_fused(&files, &matcher, &cli, &printer)?
    } else {
        search_parallel(&files, &matcher, &cli, &printer)?
    };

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
    let bytes = read_file(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
    let data = bytes.as_slice();
    if looks_binary(data) {
        return Ok(false);
    }
    let mut out = OutBuf::new();
    let stats = if cli.mode == Mode::Count && cli.threads > 1 {
        count_buf_parallel(data, matcher, cli.threads)
    } else {
        search_buf(
            data,
            matcher,
            cli.mode,
            printer.line_number,
            printer.with_filename,
            &file.display,
            &mut out,
        )
    };
    if stats.matched && !printer.quiet {
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        if cli.mode == Mode::Count {
            out.write_count(printer.with_filename, &file.display, stats.count);
        } else if cli.mode == Mode::FilesWithMatches {
            out.write_path_line(&file.display);
        }
        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    }
    Ok(stats.matched)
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

fn search_fused(
    paths: &[String],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let n = cli.threads.max(1);
    let matched = Arc::new(AtomicBool::new(false));
    let stdout = Arc::new(Mutex::new(io::BufWriter::with_capacity(
        64 * 1024,
        io::stdout(),
    )));
    let queue = Arc::new(Mutex::new(Vec::<(std::path::PathBuf, String)>::new()));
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
                });
            }
        } else if meta.is_dir() {
            queue
                .lock()
                .map_err(|e| e.to_string())?
                .push((path.to_path_buf(), walk::display_path(raw)));
            pending.fetch_add(1, Ordering::Relaxed);
        }
    }

    let matcher = matcher.clone();
    let printer = printer.clone();
    let cli = cli.clone();
    let mut handles = Vec::new();
    for _ in 0..n {
        let matched = Arc::clone(&matched);
        let stdout = Arc::clone(&stdout);
        let queue = Arc::clone(&queue);
        let cv = Arc::clone(&cv);
        let pending = Arc::clone(&pending);
        let matcher = matcher.clone();
        let printer = printer.clone();
        let cli = cli.clone();
        handles.push(thread::spawn(move || -> Result<(), String> {
            let mut out = OutBuf::new();
            loop {
                if printer.quiet && matched.load(Ordering::Relaxed) {
                    break;
                }
                let job = {
                    let mut q = queue.lock().map_err(|e| e.to_string())?;
                    loop {
                        if let Some(job) = q.pop() {
                            break Some(job);
                        }
                        if pending.load(Ordering::Relaxed) == 0 {
                            break None;
                        }
                        q = cv.wait(q).map_err(|e| e.to_string())?;
                    }
                };
                let Some((dir, display)) = job else {
                    cv.notify_all();
                    break;
                };
                let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                for entry in entries.filter_map(|e| e.ok()) {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if !cli.hidden && name_str.starts_with('.') {
                        continue;
                    }
                    let child_display = if display.is_empty() || display == "." {
                        name_str.to_string()
                    } else {
                        format!("{display}/{name_str}")
                    };
                    let path = entry.path();
                    let ty = entry.file_type().map_err(|e| format!("{}: {e}", path.display()))?;
                    if ty.is_dir() {
                        queue
                            .lock()
                            .map_err(|e| e.to_string())?
                            .push((path, child_display));
                        pending.fetch_add(1, Ordering::Relaxed);
                        cv.notify_one();
                    } else if ty.is_file() && walk::file_allowed(&path, &child_display, &cli) {
                        let file = SearchPath {
                            fs_path: path,
                            display: child_display,
                        };
                        if search_one_into(&file, &matcher, &cli, &printer, &mut out)? {
                            matched.store(true, Ordering::Relaxed);
                            if !printer.quiet && out.as_slice().len() >= 64 * 1024 {
                                let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                                out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
                            }
                        }
                    }
                }
                if pending.fetch_sub(1, Ordering::Relaxed) == 1 {
                    cv.notify_all();
                }
            }
            if !printer.quiet && !out.is_empty() {
                let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
            }
            Ok(())
        }));
    }

    let mut explicit_hit = false;
    if !explicit_files.is_empty() {
        explicit_hit = search_parallel(&explicit_files, &matcher, &cli, &printer)?;
    }
    for handle in handles {
        handle.join().map_err(|_| "worker panicked".to_string())??;
    }
    let mut lock = stdout.lock().map_err(|e| e.to_string())?;
    lock.flush().map_err(|e| e.to_string())?;
    Ok(matched.load(Ordering::Relaxed) || explicit_hit)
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
    let stdout = Arc::new(Mutex::new(io::BufWriter::with_capacity(
        64 * 1024,
        io::stdout(),
    )));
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
                    if !printer.quiet && out.as_slice().len() >= 64 * 1024 {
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

fn search_sorted_fused(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let n = cli.threads.max(1).min(files.len());
    let next_emit = Arc::new(AtomicUsize::new(0));
    let next_job = Arc::new(AtomicUsize::new(0));
    let matched = Arc::new(AtomicBool::new(false));
    let slots: Arc<Vec<Mutex<Option<Vec<u8>>>>> =
        Arc::new((0..files.len()).map(|_| Mutex::new(None)).collect());
    let stdout = Arc::new(Mutex::new(io::BufWriter::with_capacity(
        64 * 1024,
        io::stdout(),
    )));
    let matcher = matcher.clone();
    let printer = printer.clone();
    let cli = cli.clone();
    let files: Arc<[SearchPath]> = Arc::from(files.to_vec());

    thread::scope(|scope| {
        for _ in 0..n {
            let next_job = Arc::clone(&next_job);
            let next_emit = Arc::clone(&next_emit);
            let matched = Arc::clone(&matched);
            let slots = Arc::clone(&slots);
            let stdout = Arc::clone(&stdout);
            let matcher = matcher.clone();
            let printer = printer.clone();
            let cli = cli.clone();
            let files = Arc::clone(&files);
            scope.spawn(move || {
                loop {
                    let i = next_job.fetch_add(1, Ordering::Relaxed);
                    if i >= files.len() {
                        break;
                    }
                    let mut out = OutBuf::new();
                    let hit = search_one_into(&files[i], &matcher, &cli, &printer, &mut out)
                        .unwrap_or(false);
                    if hit {
                        matched.store(true, Ordering::Relaxed);
                    }
                    *slots[i].lock().unwrap() = Some(out.as_slice().to_vec());
                    if !printer.quiet {
                        loop {
                            let e = next_emit.load(Ordering::Relaxed);
                            if e >= files.len() {
                                break;
                            }
                            let buf = {
                                let ready = slots[e].lock().unwrap();
                                match ready.as_ref() {
                                    Some(buf) => buf.clone(),
                                    None => break,
                                }
                            };
                            if next_emit
                                .compare_exchange(e, e + 1, Ordering::Relaxed, Ordering::Relaxed)
                                .is_ok()
                            {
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
        let mut lock = stdout.lock().map_err(|e| e.to_string())?;
        lock.flush().map_err(|e| e.to_string())?;
    }
    Ok(matched.load(Ordering::Relaxed))
}

fn search_sorted(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let n = cli.threads.max(1).min(files.len());
    let next = Arc::new(AtomicUsize::new(0));
    let slots: Arc<Vec<Mutex<Vec<u8>>>> =
        Arc::new((0..files.len()).map(|_| Mutex::new(Vec::new())).collect());
    let matched = Arc::new(AtomicBool::new(false));
    let matcher = matcher.clone();
    let printer = printer.clone();
    let cli = cli.clone();
    let files: Arc<[SearchPath]> = Arc::from(files.to_vec());

    let mut handles = Vec::with_capacity(n);
    for _ in 0..n {
        let next = Arc::clone(&next);
        let slots = Arc::clone(&slots);
        let matched = Arc::clone(&matched);
        let matcher = matcher.clone();
        let printer = printer.clone();
        let cli = cli.clone();
        let files = Arc::clone(&files);
        handles.push(thread::spawn(move || -> Result<(), String> {
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= files.len() {
                    break;
                }
                let mut out = OutBuf::new();
                if search_one_into(&files[i], &matcher, &cli, &printer, &mut out)? {
                    matched.store(true, Ordering::Relaxed);
                    *slots[i].lock().map_err(|e| e.to_string())? = out.as_slice().to_vec();
                }
            }
            Ok(())
        }));
    }
    for handle in handles {
        handle.join().map_err(|_| "worker panicked".to_string())??;
    }

    if !printer.quiet {
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        for slot in slots.iter() {
            let buf = slot.lock().map_err(|e| e.to_string())?;
            if !buf.is_empty() {
                lock.write_all(&buf).map_err(|e| e.to_string())?;
            }
        }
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
    with_file_bytes(&file.fs_path, |data| {
        if looks_binary(data) {
            return Ok(false);
        }
        let stats = search_buf(
            data,
            matcher,
            cli.mode,
            printer.line_number,
            printer.with_filename,
            &file.display,
            out,
        );
        if stats.matched && !printer.quiet {
            match cli.mode {
                Mode::Count => out.write_count(printer.with_filename, &file.display, stats.count),
                Mode::FilesWithMatches => out.write_path_line(&file.display),
                Mode::Lines => {}
            }
        }
        Ok(stats.matched)
    })
    .map_err(|e| format!("{}: {e}", file.display))?
}
