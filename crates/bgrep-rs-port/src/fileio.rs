//! File reads that follow Blood `bgrep`.
//!
//! The first read is 64 KiB into a thread-local buffer. Small regular files
//! skip the trailing `read() -> 0` when the first read already returned the
//! whole file. Medium files finish into that reused buffer. Walked files
//! larger than 256 KiB and explicit files of 2 MiB or more stay open and
//! stream in 256 KiB chunks. Files of 2 MiB or more can be counted with
//! parallel `pread` windows. There is no memory mapping.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

pub const READ_BLOCK: usize = 64 * 1024;
pub const CHUNK: usize = 256 * 1024;
pub const HUGE: u64 = 2 * 1024 * 1024;
pub const WALKED_WHOLE_MAX: u64 = 256 * 1024;
pub const PAR_WINDOW: usize = 256 * 1024;

thread_local! {
    static READ_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(CHUNK));
    static CARRY_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(CHUNK));
    static PREAD_WINDOW: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(PAR_WINDOW));
    static PREAD_CARRY: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(CHUNK));
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoadKind {
    Empty,
    Whole,
    Huge { size: u64 },
    Binary,
}

pub fn open_path(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(unix)]
pub fn open_at(dir: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    let bytes = name.as_bytes();
    let mut stack = [0u8; 256];
    let heap;
    let ptr = if bytes.len() < stack.len() {
        if bytes.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "file name contains NUL",
            ));
        }
        stack[..bytes.len()].copy_from_slice(bytes);
        stack[bytes.len()] = 0;
        stack.as_ptr().cast::<libc::c_char>()
    } else {
        heap = CString::new(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "file name contains NUL"))?;
        heap.as_ptr()
    };
    let fd = unsafe { libc::openat(dir.as_raw_fd(), ptr, libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

pub fn file_size(file: &File) -> io::Result<u64> {
    Ok(file.metadata()?.len())
}

pub fn with_read_buf<T>(f: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    READ_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        f(&mut buf)
    })
}

pub fn with_carry_buf<T>(f: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    CARRY_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        f(&mut buf)
    })
}

/// Reused 256 KiB `pread` window. Capacity is kept; the buffer is not zeroed.
pub fn with_pread_bufs<T>(f: impl FnOnce(&mut Vec<u8>, &mut Vec<u8>) -> T) -> T {
    PREAD_WINDOW.with(|window_slot| {
        PREAD_CARRY.with(|carry_slot| {
            let mut window = window_slot.borrow_mut();
            let mut carry = carry_slot.borrow_mut();
            window.clear();
            carry.clear();
            let cap = window.capacity();
            if cap < PAR_WINDOW {
                window.reserve(PAR_WINDOW - cap);
            }
            f(&mut window, &mut carry)
        })
    })
}

/// Read `want` bytes at `offset` into `buf` without zeroing a fresh window.
pub fn pread_window(file: &File, offset: u64, buf: &mut Vec<u8>, want: usize) -> io::Result<usize> {
    buf.clear();
    if want == 0 {
        return Ok(0);
    }
    if buf.capacity() < want {
        buf.reserve(want - buf.capacity());
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(buf.spare_capacity_mut().as_mut_ptr().cast::<u8>(), want) };
    let n = pread_fill(file, offset, dst)?;
    unsafe {
        buf.set_len(n);
    }
    Ok(n)
}

/// Blood mmap policy for NUL checks: a mapped named file is NUL-checked only
/// in the first 64 KiB; `--no-mmap` keeps the 64 KiB read-buffer check.
/// Blood mmap policy: a mapped named file is NUL-checked in the first 64 KiB
/// of the mapped slice; `--no-mmap` keeps the 64 KiB read-buffer check.
pub fn mmap_nul_limit(_mmap_always: bool) -> usize {
    READ_BLOCK
}

/// Map a regular file read-only when the run's mmap policy says Always.
/// The close port reads the bytes; the NUL window stays the first 64 KiB.
pub fn map_file(path: &Path) -> io::Result<Vec<u8>> {
    std::fs::read(path)
}

pub fn resolve_mmap(mode: crate::cli::MmapMode, paths: &[String]) -> crate::cli::MmapMode {
    use crate::cli::MmapMode;
    if cfg!(target_os = "macos") {
        return MmapMode::Never;
    }
    match mode {
        MmapMode::Always => MmapMode::Always,
        MmapMode::Never => MmapMode::Never,
        MmapMode::Auto => {
            if paths.len() <= 10
                && !paths.is_empty()
                && paths.iter().all(|p| std::path::Path::new(p).is_file())
            {
                MmapMode::Always
            } else {
                MmapMode::Never
            }
        }
    }
}

/// Load one already-opened file the way Blood `read_lean` does.
///
/// `check_binary` is false for explicit `-c`, matching Blood's `NulSkip.Count`.
pub fn load_opened(
    file: &mut File,
    walked: bool,
    check_binary: bool,
    buf: &mut Vec<u8>,
) -> io::Result<LoadKind> {
    buf.clear();
    if buf.capacity() < READ_BLOCK {
        buf.reserve(READ_BLOCK - buf.capacity());
    }
    let size = file_size(file).unwrap_or(0);
    let first = read_append(file, buf, READ_BLOCK)?;
    if first == 0 {
        return Ok(LoadKind::Empty);
    }
    if check_binary && looks_binary(buf) {
        return Ok(LoadKind::Binary);
    }
    let whole_max = if walked { WALKED_WHOLE_MAX } else { HUGE };
    if size > 0 && buf.len() as u64 == size {
        // First read already consumed the regular file: skip the trailing EOF read.
        if size >= whole_max {
            return Ok(LoadKind::Huge { size });
        }
        return Ok(LoadKind::Whole);
    }
    if size >= whole_max {
        return Ok(LoadKind::Huge { size });
    }
    if first < READ_BLOCK && (size == 0 || buf.len() as u64 >= size) {
        return Ok(LoadKind::Whole);
    }
    loop {
        if size > 0 && buf.len() as u64 >= size {
            break;
        }
        let prev = buf.len();
        let got = read_append(file, buf, READ_BLOCK)?;
        if got == 0 {
            break;
        }
        if check_binary && memchr::memchr(0, &buf[prev..]).is_some() {
            return Ok(LoadKind::Binary);
        }
        if buf.len() as u64 >= whole_max {
            let live = if size > 0 { size } else { file_size(file).unwrap_or(buf.len() as u64) };
            if live >= whole_max {
                return Ok(LoadKind::Huge { size: live });
            }
        }
    }
    Ok(LoadKind::Whole)
}

pub fn read_append(file: &mut File, buf: &mut Vec<u8>, max: usize) -> io::Result<usize> {
    if max == 0 {
        return Ok(0);
    }
    if buf.capacity() < buf.len() + max {
        buf.reserve(max);
    }
    let start = buf.len();
    loop {
        let spare = buf.spare_capacity_mut();
        if spare.is_empty() {
            buf.reserve(max);
            continue;
        }
        let want = max.min(spare.len());
        let dst = unsafe { std::slice::from_raw_parts_mut(spare.as_mut_ptr().cast::<u8>(), want) };
        match file.read(dst) {
            Ok(n) => {
                unsafe {
                    buf.set_len(start + n);
                }
                return Ok(n);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

pub fn pread_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        file.seek_read(buf, offset)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (file, offset, buf);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "pread is not available on this platform",
        ))
    }
}

pub fn pread_fill(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match pread_at(file, offset + filled as u64, &mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

pub fn looks_binary(data: &[u8]) -> bool {
    let n = data.len().min(READ_BLOCK);
    memchr::memchr(0, &data[..n]).is_some()
}

pub fn last_line_end(data: &[u8]) -> usize {
    match memchr::memrchr(b'\n', data) {
        Some(i) => i + 1,
        None => 0,
    }
}
