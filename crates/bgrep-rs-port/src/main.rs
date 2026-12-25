//! `bgrep-rs-port` is the close Rust port of Blood `bgrep`.
//!
//! It follows Blood's strategy: 64 KiB first reads, 256 KiB streaming,
//! parallel `pread` counts on files of 2 MiB or more, pair-probe literal
//! scans, AVX2 newline kernels, regex lead hints with `alt_req_plan`
//! adaptive dispatch, parallel walks, and path-ordered output.

mod alt;
mod cache;
mod cli;
mod color;
mod dirent;
mod encoding;
mod fileio;
mod freq;
mod ignore;
mod literal;
mod matcher;
mod output;
mod prog;
mod regex_eng;
mod req;
mod rich;
mod search;
mod simd;
mod teddy;
mod types;
mod unicode;
mod walk;
mod zip;

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cli::{Cli, Mode, SortMode};
use fileio::open_path;
#[cfg(unix)]
use fileio::open_at;
use matcher::Matcher;
use output::{OutBuf, Printer};
use search::search_file;
use walk::{collect_files, SearchPath};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            let quiet = std::env::args().any(|a| a == "--no-messages");
            if !quiet {
                let _ = writeln!(io::stderr(), "bgrep-rs: {err}");
            }
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = cli::load_config_args(&raw)?;
    let cli = Cli::parse(args)?;
    if cli.help {
        print!("{}", cli::HELP);
        return Ok(ExitCode::SUCCESS);
    }
    if cli.version {
        println!("bgrep-rs-port {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }
    if cli.type_list {
        print!("{}", cli.type_table.list_text());
        return Ok(ExitCode::SUCCESS);
    }

    if cli.files_mode || cli.mode == Mode::Files {
        let paths = if cli.paths.is_empty() {
            vec![".".to_string()]
        } else {
            cli.paths.clone()
        };
        let files = collect_files(&paths, &cli)?;
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        for file in &files {
            let shown = apply_path_sep(&file.display, &cli);
            let _ = lock.write_all(shown.as_bytes());
            let _ = lock.write_all(if cli.null_sep { b"\0" } else { b"\n" });
        }
        return Ok(if files.is_empty() {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        });
    }

    let matcher = Matcher::new(&cli)?;
    let paths = if cli.paths.is_empty() {
        vec![".".to_string()]
    } else {
        cli.paths.clone()
    };
    cache::begin(&cli, &matcher, &paths);
    let _mmap = fileio::resolve_mmap(cli.mmap, &paths);
    let _ = fileio::mmap_nul_limit(_mmap == crate::cli::MmapMode::Always);
    let search_roots_are_dirs = paths.iter().any(|p| std::path::Path::new(p).is_dir());
    let fused = cli.threads > 1 && !cli.sort.is_path() && !cli.sort.is_time() && search_roots_are_dirs && !cli.needs_rich_search();
    let sorted_fused = cli.threads > 1 && cli.sort == SortMode::Path && search_roots_are_dirs && !cli.needs_rich_search();
    let seq_walk = cli.threads == 1 && search_roots_are_dirs;
    let files = if fused || sorted_fused || seq_walk {
        Vec::new()
    } else {
        collect_files(&paths, &cli)?
    };
    if !fused && !sorted_fused && !seq_walk && files.is_empty() {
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

    if cli.needs_rich_search() || cli.mode == Mode::CountMatches || cli.mode == Mode::FilesWithoutMatch || cli.include_zero {
        let files = if files.is_empty() {
            collect_files(&paths, &cli)?
        } else {
            files
        };
        let matched = search_rich_files(&files, &matcher, &cli, with_filename)?;
        cache::finish();
        return Ok(if matched { ExitCode::SUCCESS } else { ExitCode::from(1) });
    }

    let matched = if fused {
        search_fused(&paths, &matcher, &cli, &printer)?
    } else if sorted_fused {
        search_sorted_walk(&paths, &matcher, &cli, &printer)?
    } else if seq_walk {
        search_seq_walk(&paths, &matcher, &cli, &printer)?
    } else if files.len() == 1 {
        search_single(&files[0], &matcher, &cli, &printer)?
    } else if cli.threads == 1 {
        search_sequential(&files, &matcher, &cli, &printer)?
    } else if cli.sort == SortMode::Path {
        search_sorted_fused(&files, &matcher, &cli, &printer)?
    } else {
        search_parallel(&files, &matcher, &cli, &printer)?
    };

    cache::finish();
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
    let mut file_handle = open_path(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
    let mut out = OutBuf::new();
    let stats = search_file(
        &mut file_handle,
        false,
        matcher,
        cli.mode,
        printer.line_number,
        printer.with_filename,
        &file.display,
        cli.threads,
        &mut out,
    )
    .map_err(|e| format!("{}: {e}", file.display))?;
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
        if cli.line_buffered {
            out.flush_to(&mut lock).map_err(|e| e.to_string())?;
        } else {
            out.maybe_flush(&mut lock).map_err(|e| e.to_string())?;
        }
    }
    out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    Ok(matched)
}

fn search_seq_walk(
    paths: &[String],
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
) -> Result<bool, String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let mut out = OutBuf::new();
    let mut matched = false;
    for raw in paths {
        let path = std::path::Path::new(raw);
        let meta = std::fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if walk::file_allowed(path, raw, cli) {
                let file = SearchPath {
                    fs_path: path.to_path_buf(),
                    display: walk::display_path(raw),
                };
                if search_one_into(&file, matcher, cli, printer, &mut out)? {
                    matched = true;
                }
            }
        } else if meta.is_dir() {
            if search_seq_dir(path, &walk::display_path(raw), matcher, cli, printer, &mut out)? {
                matched = true;
            }
        } else {
            return Err(format!("{raw}: not a file or directory"));
        }
        if cli.line_buffered {
            out.flush_to(&mut lock).map_err(|e| e.to_string())?;
        } else {
            out.maybe_flush(&mut lock).map_err(|e| e.to_string())?;
        }
    }
    out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    Ok(matched)
}

fn search_seq_dir(
    dir: &std::path::Path,
    display: &str,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    let mut matched = false;
    let dir_file = std::fs::File::open(dir).ok();
    let entries = if cli.sort == SortMode::Path {
        None
    } else {
        Some(walk::list_dir_raw(dir, cli)?)
    };
    if cli.sort == SortMode::Path {
        for entry in walk::list_dir_sorted(dir, cli)? {
            let name_str = entry.name.to_string_lossy();
            let child_display = walk::child_display(display, &name_str);
            if entry.is_dir {
                if search_seq_dir(
                    &dir.join(&entry.name),
                    &child_display,
                    matcher,
                    cli,
                    printer,
                    out,
                )? {
                    matched = true;
                }
            } else if entry.is_file && walk::file_allowed(std::path::Path::new(&entry.name), &child_display, cli)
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
                    };
                    search_one_into(&file, matcher, cli, printer, out)?
                };
                if hit {
                    matched = true;
                }
            }
        }
        return Ok(matched);
    }
    let mut file_display = String::with_capacity(256);
    for entry in entries.unwrap() {
        let name = entry.name;
        let name_str = name.to_string_lossy();
        if ignore::skip_walk_entry(dir, &name, entry.is_dir, cli) {
            continue;
        }
        if entry.is_dir {
            if search_seq_dir(
                &dir.join(&name),
                &walk::child_display(display, &name_str),
                matcher,
                cli,
                printer,
                out,
            )? {
                matched = true;
            }
        } else if entry.is_file {
            walk::fill_child_display(&mut file_display, display, &name_str);
            if walk::file_allowed(std::path::Path::new(&name), &file_display, cli) {
                let hit = if let Some(dir_file) = dir_file.as_ref() {
                    search_at_into(
                        dir_file,
                        dir,
                        &name,
                        &file_display,
                        matcher,
                        cli,
                        printer,
                        out,
                    )?
                } else {
                    let file = SearchPath {
                        fs_path: dir.join(&name),
                        display: file_display.clone(),
                    };
                    search_one_into(&file, matcher, cli, printer, out)?
                };
                if hit {
                    matched = true;
                }
            }
        }
    }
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
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let stacks: Arc<Vec<Mutex<Vec<(std::path::PathBuf, String)>>>> =
        Arc::new((0..n).map(|_| Mutex::new(Vec::new())).collect());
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
                });
            }
        } else if meta.is_dir() {
            stacks[0]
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
    for worker in 0..n {
        let matched = Arc::clone(&matched);
        let stdout = Arc::clone(&stdout);
        let stacks = Arc::clone(&stacks);
        let wait_mu = Arc::clone(&wait_mu);
        let cv = Arc::clone(&cv);
        let pending = Arc::clone(&pending);
        let matcher = matcher.clone();
        let printer = printer.clone();
        let cli = cli.clone();
        handles.push(thread::spawn(move || -> Result<(), String> {
            let mut out = OutBuf::new();
            let mut local = Vec::<(std::path::PathBuf, String)>::new();
            let mut file_display = String::with_capacity(256);
            loop {
                if printer.quiet && matched.load(Ordering::Relaxed) {
                    let _guard = wait_mu.lock().map_err(|e| e.to_string())?;
                    cv.notify_all();
                    break;
                }
                let job = take_walk_job(worker, &mut local, &stacks, &pending, &wait_mu, &cv)?;
                let Some((dir, display)) = job else {
                    break;
                };
                let dir_file = std::fs::File::open(&dir).ok();
                let entries = walk::list_dir_raw(&dir, &cli)?;
                for entry in entries {
                    let name = entry.name;
                    let name_str = name.to_string_lossy();
                    if ignore::skip_walk_entry(&dir, &name, entry.is_dir, &cli) {
                        continue;
                    }
                    if entry.is_dir {
                        local.push((dir.join(&name), walk::child_display(&display, &name_str)));
                        pending.fetch_add(1, Ordering::Relaxed);
                    } else if entry.is_file {
                        walk::fill_child_display(&mut file_display, &display, &name_str);
                        if walk::file_allowed(std::path::Path::new(&name), &file_display, &cli) {
                            let hit = if let Some(dir_file) = dir_file.as_ref() {
                                search_at_into(
                                    dir_file,
                                    &dir,
                                    &name,
                                    &file_display,
                                    &matcher,
                                    &cli,
                                    &printer,
                                    &mut out,
                                )?
                            } else {
                                let file = SearchPath {
                                    fs_path: dir.join(&name),
                                    display: file_display.clone(),
                                };
                                search_one_into(&file, &matcher, &cli, &printer, &mut out)?
                            };
                            if hit {
                                matched.store(true, Ordering::Relaxed);
                                if !printer.quiet && out.as_slice().len() >= 256 * 1024 {
                                    let mut lock = stdout.lock().map_err(|e| e.to_string())?;
                                    out.flush_to(&mut *lock).map_err(|e| e.to_string())?;
                                }
                            }
                        }
                    }
                }
                if local.len() > 1 {
                    let mut shared = stacks[worker].lock().map_err(|e| e.to_string())?;
                    while local.len() > 1 {
                        if let Some(job) = local.pop() {
                            shared.push(job);
                        }
                    }
                    drop(shared);
                    let _guard = wait_mu.lock().map_err(|e| e.to_string())?;
                    cv.notify_all();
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

fn take_walk_job(
    worker: usize,
    local: &mut Vec<(std::path::PathBuf, String)>,
    stacks: &[Mutex<Vec<(std::path::PathBuf, String)>>],
    pending: &AtomicUsize,
    wait_mu: &Mutex<()>,
    cv: &std::sync::Condvar,
) -> Result<Option<(std::path::PathBuf, String)>, String> {
    loop {
        if let Some(job) = local.pop() {
            return Ok(Some(job));
        }
        if let Some(job) = stacks[worker].lock().map_err(|e| e.to_string())?.pop() {
            return Ok(Some(job));
        }
        for offset in 1..stacks.len() {
            let victim = (worker + offset) % stacks.len();
            if let Some(job) = stacks[victim].lock().map_err(|e| e.to_string())?.pop() {
                return Ok(Some(job));
            }
        }
        if pending.load(Ordering::Relaxed) == 0 {
            return Ok(None);
        }
        let guard = wait_mu.lock().map_err(|e| e.to_string())?;
        if pending.load(Ordering::Relaxed) == 0 {
            return Ok(None);
        }
        // Recheck queues after parking so a publish cannot be missed.
        let mut found = false;
        for stack in stacks.iter() {
            if !stack.lock().map_err(|e| e.to_string())?.is_empty() {
                found = true;
                break;
            }
        }
        if found {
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
            && walk::file_allowed(std::path::Path::new(&entry.name), &child_display, cli)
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
        for _ in 0..workers {
            scope.spawn(|| {
                let mut out = OutBuf::new();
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
                    sink.publish(seq, out.take(), printer.quiet, &stdout);
                }
            });
        }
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
    if cache::may_skip(&file.fs_path, matcher.hints(), cache::enabled(cli.cache)) {
        return Ok(false);
    }
    let mut handle = open_path(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
    let hit = search_opened(&mut handle, true, &file.display, matcher, cli, printer, out)?;
    if cache::enabled(cli.cache) {
        if let Ok(data) = std::fs::read(&file.fs_path) {
            cache::remember(&file.fs_path, &data, true);
        }
    }
    Ok(hit)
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
    let fs_path = dir_path.join(name);
    if cache::may_skip(&fs_path, matcher.hints(), cache::enabled(cli.cache)) {
        return Ok(false);
    }
    #[cfg(unix)]
    let mut handle = open_at(dir_file, name).map_err(|e| format!("{display}: {e}"))?;
    #[cfg(not(unix))]
    let mut handle = open_path(&fs_path).map_err(|e| format!("{display}: {e}"))?;
    let _ = (dir_file, dir_path);
    let hit = search_opened(&mut handle, true, display, matcher, cli, printer, out)?;
    if cache::enabled(cli.cache) {
        if let Ok(data) = std::fs::read(&fs_path) {
            cache::remember(&fs_path, &data, true);
        }
    }
    Ok(hit)
}

fn apply_path_sep(path: &str, cli: &Cli) -> String {
    if let Some(sep) = cli.path_separator {
        path.replace(['/', '\\'], &(sep as char).to_string())
    } else {
        path.to_string()
    }
}

fn search_rich_files(
    files: &[SearchPath],
    matcher: &Matcher,
    cli: &Cli,
    with_filename: bool,
) -> Result<bool, String> {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let mut out = OutBuf::new();
    let mut stats = rich::RunStats::default();
    let mut matched = false;
    for file in files {
        if cache::may_skip(&file.fs_path, matcher.hints(), cache::enabled(cli.cache)) {
            continue;
        }
        let mut data = if cli.search_zip && zip::looks_compressed(&file.fs_path, &[]) {
            zip::decompress_file(&file.fs_path)?
        } else if fileio::resolve_mmap(cli.mmap, &cli.paths) == crate::cli::MmapMode::Always {
            fileio::map_file(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?
        } else {
            std::fs::read(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?
        };
        if cli.search_zip {
            let head = data.get(..8).unwrap_or(&data);
            if zip::looks_compressed(&file.fs_path, head) {
                data = zip::decompress_bytes(&file.fs_path, &data)?;
            }
        }
        data = encoding::decode(&data, cli.encoding);
        cache::remember(&file.fs_path, &data, cache::enabled(cli.cache));
        let explicit = true;
        if rich::search_rich(
            &data,
            matcher,
            cli,
            with_filename,
            &file.display,
            explicit,
            &mut out,
            &mut stats,
        ) {
            matched = true;
        }
    }
    if cli.stats && !cli.quiet {
        rich::write_stats(&mut out, &stats);
    }
    if !cli.quiet || cli.stats {
        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    }
    Ok(matched || (cli.mode == Mode::FilesWithoutMatch && stats.files_searched > stats.files_matched))
}

fn search_opened(
    file: &mut std::fs::File,
    walked: bool,
    display: &str,
    matcher: &Matcher,
    cli: &Cli,
    printer: &Printer,
    out: &mut OutBuf,
) -> Result<bool, String> {
    if cli.search_zip || cli.encoding != crate::cli::Encoding::Auto || cli.text || cli.binary {
        let mut data = Vec::new();
        use std::io::Read;
        file.read_to_end(&mut data).map_err(|e| format!("{display}: {e}"))?;
        if cli.search_zip {
            data = zip::decompress_bytes(std::path::Path::new(display), &data)?;
        }
        data = encoding::decode(&data, cli.encoding);
        let mut stats = rich::RunStats::default();
        let hit = rich::search_rich(&data, matcher, cli, printer.with_filename, display, !walked, out, &mut stats);
        return Ok(hit);
    }
    let stats = search_file(
        file,
        walked,
        matcher,
        cli.mode,
        printer.line_number,
        printer.with_filename,
        display,
        cli.threads,
        out,
    )
    .map_err(|e| format!("{display}: {e}"))?;
    if stats.matched && !printer.quiet {
        match cli.mode {
            Mode::Count | Mode::CountMatches => out.write_count(printer.with_filename, display, stats.count),
            Mode::FilesWithMatches | Mode::FilesWithoutMatch | Mode::Files => out.write_path_line(display),
            Mode::Lines => {}
        }
    }
    Ok(stats.matched)
}
