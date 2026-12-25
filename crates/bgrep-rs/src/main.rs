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
mod ignore;
mod matcher;
mod output;
mod rich;
mod search;
mod types;
mod walk;
mod zip;

use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use cli::{Cli, Mode};
use fileio::{looks_binary, read_file, with_file_at, with_file_bytes};
use matcher::Matcher;
use output::{OutBuf, Printer};
use search::{count_buf_parallel, search_buf};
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
    let files = if fused || sorted_fused {
        Vec::new()
    } else {
        collect_files(&paths, &cli)?
    };
    if !fused && !sorted_fused && files.is_empty() {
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
    let needles = cache::required_needles(matcher);
    if cli.cache && cache::can_skip(&file.fs_path, &needles) {
        return Ok(false);
    }
    let bytes = read_file(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
    let data = bytes.as_slice();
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
                    walked: false,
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
            out.set_line_buffered(cli.line_buffered);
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
                let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                for entry in entries.filter_map(|e| e.ok()) {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    let ty = entry
                        .file_type()
                        .map_err(|e| format!("{}: {e}", dir.join(&name).display()))?;
                    let hidden = name_str.starts_with('.');
                    if ignore::skip_walk_entry_hidden(&dir, &name, ty.is_dir(), &cli, hidden) {
                        continue;
                    }
                    if ty.is_dir() {
                        local.push((dir.join(&name), walk::child_display(&display, &name_str)));
                        pending.fetch_add(1, Ordering::Relaxed);
                    } else if ty.is_file() {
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
                                    walked: true,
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
        for _ in 0..workers {
            scope.spawn(|| {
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
    let needles = cache::required_needles(matcher);
    if cli.cache && cache::can_skip(&file.fs_path, &needles) {
        return Ok(false);
    }
    with_file_bytes(&file.fs_path, |data| {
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
    let path = dir_path.join(name);
    let needles = cache::required_needles(matcher);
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
        search_loaded(data, display, true, matcher, cli, printer, out)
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
        search_loaded(data, display, true, matcher, cli, printer, out)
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
    if cli.search_zip && zip::looks_compressed(path, data.get(..8).unwrap_or(data)) {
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
        if cli.json {
            rich::write_json_summary(&mut out, &stats, rich::elapsed_ns_since(run_start));
        } else if cli.stats && !cli.quiet {
            rich::write_stats(&mut out, &stats);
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
            let needles = cache::required_needles(matcher);
            if cli.cache && cache::can_skip(&file.fs_path, &needles) {
                continue;
            }
            owned = std::fs::read(&file.fs_path).map_err(|e| format!("{}: {e}", file.display))?;
            if cli.cache {
                cache::record(&file.fs_path, &needles, &owned);
            }
        }
        let search_bytes = decode_for_search(&file.fs_path, &owned, cli, file.walked)?;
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
    }
    if cli.json {
        rich::write_json_summary(&mut out, &stats, rich::elapsed_ns_since(run_start));
    } else if cli.stats && !cli.quiet {
        rich::write_stats(&mut out, &stats);
    }
    if !cli.quiet || cli.stats || cli.json {
        out.flush_to(&mut lock).map_err(|e| e.to_string())?;
    }
    Ok(matched
        || (cli.mode == Mode::FilesWithoutMatch && stats.files_searched > stats.files_matched))
}
