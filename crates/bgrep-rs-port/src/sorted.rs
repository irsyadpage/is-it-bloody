//! Blood `--sort path` DFS key heap, admission control, and progressive flush.
//!
//! Work items sit in a binary min-heap ordered by `dfs_key`. The root owns
//! `[0, ROOT_DFS_HI)`. Each listed directory splits that span by plan-step
//! stride so file batches and child directories keep DFS order. Soft/hard
//! reorder caps match Blood (192 KiB / 384 KiB). Stdout flushes grow
//! `1K -> 1K -> 8K -> 64K -> 32K` so a short `head` can stop early.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;

use crate::cli::Cli;
use crate::matcher::Matcher;
use crate::output::OutBuf;
use crate::walk::{self, SearchPath};

pub const ROOT_DFS_HI: u64 = 4_611_686_018_427_387_904;
const FLUSH_COALESCE_BYTES: usize = 32_768;
const SUB_BATCH_MAX: usize = 32_768;
const IN_FLIGHT_RESERVE_MAX: usize = 16_384;

#[derive(Clone)]
struct DirSlot {
    dir_rel: PathBuf,
    display: String,
    parent_dir_id: u32,
    parent_step_idx: u32,
    dfs_lo: u64,
    dfs_hi: u64,
    listed: bool,
    plan: Vec<PlanStep>,
    batches: Vec<Option<Vec<u8>>>,
    batch_done: Vec<bool>,
}

#[derive(Clone, Copy)]
enum PlanStep {
    Files { batch_idx: u32 },
    SubDir { child_dir_id: u32 },
}

#[derive(Clone)]
struct DirTask {
    dir_id: u32,
    dfs_key: u64,
    depth: u32,
    path: PathBuf,
    display: String,
}

#[derive(Clone)]
struct FileTask {
    dir_id: u32,
    dfs_key: u64,
    step_idx: u32,
    batch_idx: u32,
    files: Vec<SearchPath>,
    reserved: usize,
    deferred_huge: bool,
}

#[derive(Clone)]
enum WorkItem {
    Dir(DirTask),
    Files(FileTask),
}

impl WorkItem {
    fn key(&self) -> u64 {
        match self {
            WorkItem::Dir(d) => d.dfs_key,
            WorkItem::Files(f) => f.dfs_key,
        }
    }
}

#[derive(Clone, Copy)]
struct FrontierFrame {
    dir_id: u32,
    step_idx: u32,
}

struct WalkState {
    dirs: Vec<DirSlot>,
    heap: Vec<WorkItem>,
    frontier: Vec<FrontierFrame>,
    coalesce: Vec<u8>,
    buffered_bytes: usize,
    in_flight_reserved: usize,
    active_flush_bytes: usize,
    pending_units: usize,
    parked: usize,
    flushing: bool,
    printed_any: bool,
    matched: bool,
    had_error: bool,
    flushes_done: u64,
    done: bool,
}

impl WalkState {
    fn live_bytes(&self) -> usize {
        self.buffered_bytes + self.coalesce.len() + self.active_flush_bytes
    }
}

fn new_dir_slot(parent_dir_id: u32, parent_step_idx: u32, dfs_lo: u64, dfs_hi: u64) -> DirSlot {
    DirSlot {
        dir_rel: PathBuf::new(),
        display: String::new(),
        parent_dir_id,
        parent_step_idx,
        dfs_lo,
        dfs_hi,
        listed: false,
        plan: Vec::new(),
        batches: Vec::new(),
        batch_done: Vec::new(),
    }
}

fn progressive_flush_threshold(flushes_done: u64, cap: usize) -> usize {
    let step = if flushes_done < 2 {
        1024
    } else if flushes_done == 2 {
        8192
    } else if flushes_done == 3 {
        65536
    } else {
        cap
    };
    step.min(cap)
}

fn is_exact_frontier_item(st: &WalkState, item: &WorkItem) -> bool {
    let Some(f) = st.frontier.last() else {
        return false;
    };
    let fd = f.dir_id as usize;
    if fd >= st.dirs.len() {
        return false;
    }
    match item {
        WorkItem::Dir(dt) => {
            if !st.dirs[fd].listed {
                dt.dir_id == f.dir_id
            } else {
                let step = f.step_idx as usize;
                step < st.dirs[fd].plan.len()
                    && matches!(
                        st.dirs[fd].plan[step],
                        PlanStep::SubDir { child_dir_id } if child_dir_id == dt.dir_id
                    )
            }
        }
        WorkItem::Files(ft) => {
            st.dirs[fd].listed && ft.dir_id == f.dir_id && ft.step_idx == f.step_idx
        }
    }
}

fn is_under_frontier(st: &WalkState, item: &WorkItem, f: FrontierFrame) -> bool {
    let cur = match item {
        WorkItem::Dir(dt) => dt.dir_id,
        WorkItem::Files(ft) => ft.dir_id,
    };
    if cur == f.dir_id {
        return match item {
            WorkItem::Dir(_) => true,
            WorkItem::Files(ft) => ft.step_idx >= f.step_idx,
        };
    }
    if cur == 0 {
        return false;
    }
    let mut cur = cur;
    let mut guard = st.dirs.len() + 1;
    while cur != 0 && guard > 0 {
        guard -= 1;
        let idx = cur as usize;
        if idx >= st.dirs.len() {
            return false;
        }
        let p = st.dirs[idx].parent_dir_id;
        if p == f.dir_id {
            return st.dirs[idx].parent_step_idx >= f.step_idx;
        }
        cur = p;
    }
    false
}

fn heap_sift_up(heap: &mut [WorkItem], mut i: usize) {
    while i > 0 {
        let p = (i - 1) / 2;
        if heap[i].key() >= heap[p].key() {
            break;
        }
        heap.swap(i, p);
        i = p;
    }
}

fn heap_push(heap: &mut Vec<WorkItem>, item: WorkItem) {
    heap.push(item);
    let i = heap.len() - 1;
    heap_sift_up(heap, i);
}

fn heap_remove_at(heap: &mut Vec<WorkItem>, idx: usize) -> Option<WorkItem> {
    let n = heap.len();
    if idx >= n {
        return None;
    }
    heap.swap(idx, n - 1);
    let out = heap.pop()?;
    let m = heap.len();
    if idx < m {
        if idx > 0 && heap[idx].key() < heap[(idx - 1) / 2].key() {
            heap_sift_up(heap, idx);
        } else {
            let mut i = idx;
            loop {
                let l = i * 2 + 1;
                if l >= m {
                    break;
                }
                let r = l + 1;
                let s = if r < m && heap[r].key() < heap[l].key() {
                    r
                } else {
                    l
                };
                if heap[i].key() <= heap[s].key() {
                    break;
                }
                heap.swap(i, s);
                i = s;
            }
        }
    }
    Some(out)
}

fn find_admissible(st: &WalkState, soft: usize, hard: usize) -> Option<(usize, bool)> {
    if st.heap.is_empty() {
        return None;
    }
    let live = st.live_bytes();
    if live + st.in_flight_reserved < soft {
        let exact = is_exact_frontier_item(st, &st.heap[0]);
        return Some((0, exact));
    }
    if st.flushing && live >= hard {
        return None;
    }
    if is_exact_frontier_item(st, &st.heap[0]) {
        return Some((0, true));
    }
    let Some(f) = st.frontier.last().copied() else {
        return None;
    };
    let allow_under = live + st.in_flight_reserved < hard;
    let mut best: Option<usize> = None;
    let mut best_key = u64::MAX;
    for (i, item) in st.heap.iter().enumerate() {
        if is_exact_frontier_item(st, item) {
            return Some((i, true));
        }
        if allow_under && is_under_frontier(st, item, f) {
            if let WorkItem::Files(ft) = item {
                if ft.deferred_huge && live >= soft {
                    continue;
                }
            }
            let k = item.key();
            if k < best_key {
                best_key = k;
                best = Some(i);
            }
        }
    }
    best.map(|i| (i, false))
}

fn drain_frontier(st: &mut WalkState, max_coalesce: usize) {
    while let Some(top) = st.frontier.len().checked_sub(1) {
        let dir_id = st.frontier[top].dir_id as usize;
        let step = st.frontier[top].step_idx as usize;
        if dir_id >= st.dirs.len() || !st.dirs[dir_id].listed {
            break;
        }
        if step >= st.dirs[dir_id].plan.len() {
            st.dirs[dir_id].plan.clear();
            st.dirs[dir_id].batches.clear();
            st.dirs[dir_id].batch_done.clear();
            st.frontier.pop();
            continue;
        }
        match st.dirs[dir_id].plan[step] {
            PlanStep::SubDir { child_dir_id } => {
                st.frontier[top].step_idx += 1;
                st.frontier.push(FrontierFrame {
                    dir_id: child_dir_id,
                    step_idx: 0,
                });
            }
            PlanStep::Files { batch_idx } => {
                let b = batch_idx as usize;
                let has = st.dirs[dir_id].batches.get(b).and_then(|s| s.as_ref()).is_some();
                let done = st.dirs[dir_id].batch_done.get(b).copied().unwrap_or(false);
                if (!has && !done) || (has && st.coalesce.len() >= max_coalesce) {
                    break;
                }
                if has {
                    if let Some(chunk) = st.dirs[dir_id].batches[b].take() {
                        st.buffered_bytes = st.buffered_bytes.saturating_sub(chunk.len());
                        if !chunk.is_empty() {
                            st.printed_any = true;
                            st.coalesce.extend_from_slice(&chunk);
                        }
                    }
                }
                if done {
                    st.frontier[top].step_idx += 1;
                } else {
                    break;
                }
            }
        }
    }
}

struct FileBatch {
    files: Vec<SearchPath>,
    order_pos: u32,
}

struct ChildDir {
    path: PathBuf,
    display: String,
    order_pos: u32,
}

fn partition_sorted_dir(
    dir: &Path,
    display: &str,
    cli: &Cli,
    depth: u32,
) -> Result<(Vec<ChildDir>, Vec<FileBatch>, u32), String> {
    let mut entries = walk::list_dir_sorted_at(dir, cli, depth as usize)?;
    if cli.sort.reverse() {
        entries.reverse();
    }
    let has_dirs = entries.iter().any(|e| e.is_dir);
    let batch_n = if depth > 0 && !has_dirs && !cli.search_zip {
        256
    } else {
        walk::walk_batch_files(cli, true)
    };
    let mut subdirs = Vec::new();
    let mut batches = Vec::new();
    let mut cur = Vec::new();
    let mut order_pos = 0u32;
    for entry in entries {
        let name_str = entry.name.to_string_lossy();
        let child_display = walk::child_display(display, &name_str);
        let path = dir.join(&entry.name);
        if entry.is_dir {
            if !cur.is_empty() {
                batches.push(FileBatch {
                    files: std::mem::take(&mut cur),
                    order_pos,
                });
                order_pos += 1;
            }
            subdirs.push(ChildDir {
                path,
                display: child_display,
                order_pos,
            });
            order_pos += 1;
        } else if entry.is_file && walk::file_allowed(&path, &child_display, cli) {
            cur.push(SearchPath {
                fs_path: path,
                display: child_display,
                walked: true,
            });
            if cur.len() >= batch_n {
                batches.push(FileBatch {
                    files: std::mem::take(&mut cur),
                    order_pos,
                });
                order_pos += 1;
            }
        }
    }
    if !cur.is_empty() {
        batches.push(FileBatch {
            files: cur,
            order_pos,
        });
        order_pos += 1;
    }
    Ok((subdirs, batches, order_pos))
}

fn publish_dir_plan(
    st: &mut WalkState,
    dir_id: u32,
    dir_depth: u32,
    path: PathBuf,
    display: String,
    subdirs: Vec<ChildDir>,
    batches: Vec<FileBatch>,
    total_steps: u32,
    consume_self: bool,
) {
    let d_idx = dir_id as usize;
    if d_idx >= st.dirs.len() {
        return;
    }
    let n_steps = total_steps as u64;
    let p_lo = st.dirs[d_idx].dfs_lo;
    let p_hi = st.dirs[d_idx].dfs_hi;
    let p_span = p_hi.saturating_sub(p_lo);
    let stride = if n_steps > 0 && p_span >= n_steps + 1 {
        p_span / (n_steps + 1)
    } else {
        0
    };
    let mut plan = vec![PlanStep::Files { batch_idx: 0 }; total_steps as usize];
    let mut child_ids = Vec::new();
    for sd in &subdirs {
        let cid = st.dirs.len() as u32;
        let sp = sd.order_pos;
        let c_lo = if stride > 0 {
            p_lo + stride * sp as u64
        } else {
            p_lo
        };
        let c_hi = if stride > 0 { c_lo + stride } else { p_hi };
        st.dirs.push(new_dir_slot(dir_id, sp, c_lo, c_hi));
        if (sp as usize) < plan.len() {
            plan[sp as usize] = PlanStep::SubDir { child_dir_id: cid };
        }
        child_ids.push(cid);
    }
    for (bi, batch) in batches.iter().enumerate() {
        if (batch.order_pos as usize) < plan.len() {
            plan[batch.order_pos as usize] = PlanStep::Files {
                batch_idx: bi as u32,
            };
        }
    }
    st.dirs[d_idx].dir_rel = path;
    st.dirs[d_idx].display = display;
    st.dirs[d_idx].plan = plan;
    st.dirs[d_idx].batches = vec![None; batches.len()];
    st.dirs[d_idx].batch_done = vec![false; batches.len()];
    st.dirs[d_idx].listed = true;

    st.pending_units += subdirs.len() + batches.len();
    if consume_self && st.pending_units > 0 {
        st.pending_units -= 1;
    }

    let mut subdirs = subdirs;
    let mut batches = batches;
    let mut pos = total_steps;
    while pos > 0 {
        pos -= 1;
        let key = if stride > 0 {
            p_lo + stride * pos as u64
        } else {
            p_lo
        };
        if subdirs.last().map(|s| s.order_pos) == Some(pos) {
            let sd = subdirs.pop().unwrap();
            let cid = child_ids.pop().unwrap();
            heap_push(&mut st.heap, WorkItem::Dir(DirTask {
                dir_id: cid,
                dfs_key: key,
                depth: dir_depth + 1,
                path: sd.path,
                display: sd.display,
            }));
        } else if batches.last().map(|b| b.order_pos) == Some(pos) {
            let pb = batches.pop().unwrap();
            let b_idx = batches.len() as u32;
            heap_push(&mut st.heap, WorkItem::Files(FileTask {
                dir_id,
                dfs_key: key,
                step_idx: pos,
                batch_idx: b_idx,
                files: pb.files,
                reserved: 0,
                deferred_huge: false,
            }));
        }
    }
}

pub fn search_sorted_dfs<F>(
    paths: &[String],
    matcher: &Matcher,
    cli: &Cli,
    quiet: bool,
    mut search_file: F,
) -> Result<bool, String>
where
    F: FnMut(&SearchPath, &mut OutBuf) -> Result<bool, String> + Send + Clone + 'static,
{
    let n = cli.threads.max(1);
    if n <= 1 {
        return search_sorted_serial(paths, cli, quiet, &mut search_file);
    }

    let mut roots = Vec::new();
    for raw in paths {
        if raw == "-" {
            let mut out = OutBuf::new();
            let hit = search_file(
                &SearchPath {
                    fs_path: PathBuf::from("-"),
                    display: "<stdin>".to_string(),
                    walked: false,
                },
                &mut out,
            )?;
            if !quiet {
                let mut stdout = io::stdout().lock();
                stdout.write_all(out.as_slice()).map_err(|e| e.to_string())?;
            }
            let _ = hit;
            continue;
        }
        let path = Path::new(raw);
        let meta = std::fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if walk::file_allowed(path, raw, cli) {
                let mut out = OutBuf::new();
                let _ = search_file(
                    &SearchPath {
                        fs_path: path.to_path_buf(),
                        display: walk::display_path(raw),
                        walked: false,
                    },
                    &mut out,
                )?;
                if !quiet {
                    let mut stdout = io::stdout().lock();
                    stdout.write_all(out.as_slice()).map_err(|e| e.to_string())?;
                }
            }
        } else if meta.is_dir() {
            roots.push((path.to_path_buf(), walk::display_path(raw)));
        } else {
            return Err(format!("{raw}: not a file or directory"));
        }
    }
    if roots.is_empty() {
        return Ok(false);
    }

    let mut any = false;
    for (root, display) in roots {
        if search_sorted_root(&root, &display, matcher, cli, quiet, n, search_file.clone())? {
            any = true;
        }
    }
    Ok(any)
}

fn search_sorted_serial<F>(
    paths: &[String],
    cli: &Cli,
    quiet: bool,
    search_file: &mut F,
) -> Result<bool, String>
where
    F: FnMut(&SearchPath, &mut OutBuf) -> Result<bool, String>,
{
    let mut matched = false;
    let mut stdout = io::BufWriter::with_capacity(64 * 1024, io::stdout());
    for raw in paths {
        let path = Path::new(raw);
        if raw == "-" {
            let mut out = OutBuf::new();
            if search_file(
                &SearchPath {
                    fs_path: PathBuf::from("-"),
                    display: "<stdin>".into(),
                    walked: false,
                },
                &mut out,
            )? {
                matched = true;
            }
            if !quiet {
                stdout.write_all(out.as_slice()).map_err(|e| e.to_string())?;
            }
            continue;
        }
        let meta = std::fs::metadata(path).map_err(|e| format!("{raw}: {e}"))?;
        if meta.is_file() {
            if walk::file_allowed(path, raw, cli) {
                let mut out = OutBuf::new();
                if search_file(
                    &SearchPath {
                        fs_path: path.to_path_buf(),
                        display: walk::display_path(raw),
                        walked: false,
                    },
                    &mut out,
                )? {
                    matched = true;
                }
                if !quiet {
                    stdout.write_all(out.as_slice()).map_err(|e| e.to_string())?;
                }
            }
        } else if meta.is_dir() {
            if search_sorted_serial_dir(path, &walk::display_path(raw), cli, quiet, search_file, &mut stdout, 0)?
            {
                matched = true;
            }
        }
    }
    stdout.flush().map_err(|e| e.to_string())?;
    Ok(matched)
}

fn search_sorted_serial_dir<F, W: Write>(
    dir: &Path,
    display: &str,
    cli: &Cli,
    quiet: bool,
    search_file: &mut F,
    stdout: &mut W,
    depth: usize,
) -> Result<bool, String>
where
    F: FnMut(&SearchPath, &mut OutBuf) -> Result<bool, String>,
{
    let mut matched = false;
    let mut entries = walk::list_dir_sorted_at(dir, cli, depth)?;
    if cli.sort.reverse() {
        entries.reverse();
    }
    for entry in entries {
        let name_str = entry.name.to_string_lossy();
        let child = walk::child_display(display, &name_str);
        if entry.is_dir {
            if search_sorted_serial_dir(
                &dir.join(&entry.name),
                &child,
                cli,
                quiet,
                search_file,
                stdout,
                depth + 1,
            )? {
                matched = true;
            }
        } else if entry.is_file && walk::file_allowed(&dir.join(&entry.name), &child, cli) {
            let mut out = OutBuf::new();
            if search_file(
                &SearchPath {
                    fs_path: dir.join(&entry.name),
                    display: child,
                    walked: true,
                },
                &mut out,
            )? {
                matched = true;
            }
            if !quiet {
                stdout.write_all(out.as_slice()).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(matched)
}

fn search_sorted_root<F>(
    root: &Path,
    display: &str,
    _matcher: &Matcher,
    cli: &Cli,
    quiet: bool,
    workers: usize,
    search_file: F,
) -> Result<bool, String>
where
    F: FnMut(&SearchPath, &mut OutBuf) -> Result<bool, String> + Send + Clone + 'static,
{
    let (subdirs, batches, total_steps) = partition_sorted_dir(root, display, cli, 0)?;
    if subdirs.is_empty() && batches.len() <= 1 {
        let mut search_file = search_file;
        return search_sorted_serial(
            &[root.to_string_lossy().into_owned()],
            cli,
            quiet,
            &mut search_file,
        );
    }

    let mut init = WalkState {
        dirs: vec![new_dir_slot(0, 0, 0, ROOT_DFS_HI)],
        heap: Vec::new(),
        frontier: vec![FrontierFrame {
            dir_id: 0,
            step_idx: 0,
        }],
        coalesce: Vec::new(),
        buffered_bytes: 0,
        in_flight_reserved: 0,
        active_flush_bytes: 0,
        pending_units: 0,
        parked: 0,
        flushing: false,
        printed_any: false,
        matched: false,
        had_error: false,
        flushes_done: 0,
        done: false,
    };
    publish_dir_plan(
        &mut init,
        0,
        0,
        root.to_path_buf(),
        display.to_string(),
        subdirs,
        batches,
        total_steps,
        false,
    );

    let state = Mutex::new(init);
    let cv = Condvar::new();
    let err = Mutex::new(None::<String>);
    let stop = AtomicBool::new(false);
    let workers = workers.min(32).max(1);
    let soft = walk::REORDER_SOFT_CAP;
    let hard = walk::REORDER_HARD_CAP;
    let unit_reserve = (soft / 4).clamp(256, IN_FLIGHT_RESERVE_MAX);

    thread::scope(|scope| {
        for _ in 0..workers {
            let search_file = search_file.clone();
            let state = &state;
            let cv = &cv;
            let err = &err;
            let stop = &stop;
            scope.spawn(move || {
                let mut search_file = search_file;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let work = {
                        let mut st = state.lock().unwrap();
                        loop {
                            if st.done || st.pending_units == 0 && st.heap.is_empty() {
                                st.done = true;
                                cv.notify_all();
                                return;
                            }
                            if let Some((idx, exact)) = find_admissible(&st, soft, hard) {
                                if let Some(item) = heap_remove_at(&mut st.heap, idx) {
                                    if let WorkItem::Files(ft) = &item {
                                        if !exact {
                                            st.in_flight_reserved += unit_reserve;
                                        }
                                        let _ = ft;
                                    }
                                    break Some(item);
                                }
                            }
                            st.parked += 1;
                            st = cv.wait(st).unwrap();
                            if st.parked > 0 {
                                st.parked -= 1;
                            }
                            if st.done {
                                return;
                            }
                        }
                    };
                    let Some(item) = work else {
                        break;
                    };
                    match item {
                        WorkItem::Dir(dt) => {
                            match partition_sorted_dir(&dt.path, &dt.display, cli, dt.depth) {
                                Ok((subdirs, batches, total_steps)) => {
                                    let mut st = state.lock().unwrap();
                                    publish_dir_plan(
                                        &mut st,
                                        dt.dir_id,
                                        dt.depth,
                                        dt.path,
                                        dt.display,
                                        subdirs,
                                        batches,
                                        total_steps,
                                        true,
                                    );
                                    flush_ready(&mut st, quiet, soft);
                                    cv.notify_all();
                                }
                                Err(e) => {
                                    let mut slot = err.lock().unwrap();
                                    if slot.is_none() {
                                        *slot = Some(e);
                                    }
                                    let mut st = state.lock().unwrap();
                                    if st.pending_units > 0 {
                                        st.pending_units -= 1;
                                    }
                                    st.had_error = true;
                                    cv.notify_all();
                                }
                            }
                        }
                        WorkItem::Files(ft) => {
                            let mut out = OutBuf::new();
                            let mut hit = false;
                            for file in &ft.files {
                                match search_file(file, &mut out) {
                                    Ok(true) => hit = true,
                                    Ok(false) => {}
                                    Err(e) => {
                                        let mut slot = err.lock().unwrap();
                                        if slot.is_none() {
                                            *slot = Some(e);
                                        }
                                    }
                                }
                                if out.as_slice().len() >= SUB_BATCH_MAX {
                                    break;
                                }
                            }
                            let chunk = out.take();
                            let mut st = state.lock().unwrap();
                            if ft.reserved > 0 {
                                st.in_flight_reserved =
                                    st.in_flight_reserved.saturating_sub(ft.reserved);
                            } else if st.in_flight_reserved >= unit_reserve {
                                st.in_flight_reserved -= unit_reserve;
                            }
                            let d = ft.dir_id as usize;
                            let b = ft.batch_idx as usize;
                            if d < st.dirs.len() && b < st.dirs[d].batches.len() {
                                st.buffered_bytes += chunk.len();
                                if let Some(prev) = st.dirs[d].batches[b].take() {
                                    let mut merged = prev;
                                    merged.extend_from_slice(&chunk);
                                    st.dirs[d].batches[b] = Some(merged);
                                } else {
                                    st.dirs[d].batches[b] = Some(chunk);
                                }
                                st.dirs[d].batch_done[b] = true;
                            }
                            if st.pending_units > 0 {
                                st.pending_units -= 1;
                            }
                            if hit {
                                st.matched = true;
                            }
                            flush_ready(&mut st, quiet, soft);
                            cv.notify_all();
                        }
                    }
                }
            });
        }
    });

    if let Some(e) = err.into_inner().unwrap() {
        return Err(e);
    }
    let mut st = state.into_inner().unwrap();
    drain_frontier(&mut st, usize::MAX);
    if !quiet && !st.coalesce.is_empty() {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&st.coalesce)
            .map_err(|e| e.to_string())?;
        stdout.flush().map_err(|e| e.to_string())?;
    }
    Ok(st.matched)
}

fn flush_ready(st: &mut WalkState, quiet: bool, soft: usize) {
    drain_frontier(st, FLUSH_COALESCE_BYTES * 2);
    let thresh = progressive_flush_threshold(st.flushes_done, FLUSH_COALESCE_BYTES);
    let should = !st.coalesce.is_empty()
        && (st.pending_units == 0 || st.coalesce.len() >= thresh || st.live_bytes() >= soft);
    if should && !quiet {
        st.flushing = true;
        st.flushes_done += 1;
        st.active_flush_bytes = st.coalesce.len();
        let chunk = std::mem::take(&mut st.coalesce);
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(&chunk);
        st.flushing = false;
        st.active_flush_bytes = 0;
    } else if should && quiet {
        st.coalesce.clear();
        st.flushes_done += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_dfs_hi_matches_blood() {
        assert_eq!(ROOT_DFS_HI, 4_611_686_018_427_387_904);
    }

    #[test]
    fn progressive_flush_grows_then_caps() {
        assert_eq!(progressive_flush_threshold(0, 32768), 1024);
        assert_eq!(progressive_flush_threshold(1, 32768), 1024);
        assert_eq!(progressive_flush_threshold(2, 32768), 8192);
        assert_eq!(progressive_flush_threshold(3, 32768), 32768);
        assert_eq!(progressive_flush_threshold(9, 32768), 32768);
    }
}
