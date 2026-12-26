//! File reads for the search loop.
//!
//! Small files are read into a thread-local buffer. On Unix, walked files are
//! opened with `openat` so the directory listing does not need a full path
//! lookup for every name.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use memmap2::Mmap;
use std::sync::atomic::{AtomicBool, Ordering};

const READ_BLOCK: usize = 512 * 1024;
static MMAP_NEVER: AtomicBool = AtomicBool::new(false);
static MMAP_ALWAYS: AtomicBool = AtomicBool::new(false);

pub fn set_mmap_policy(never: bool, always: bool) {
    MMAP_NEVER.store(never, Ordering::Relaxed);
    MMAP_ALWAYS.store(always, Ordering::Relaxed);
}

fn mmap_allowed(len_hint: usize) -> bool {
    if MMAP_NEVER.load(Ordering::Relaxed) {
        return false;
    }
    if MMAP_ALWAYS.load(Ordering::Relaxed) {
        return true;
    }
    len_hint >= READ_BLOCK
}

thread_local! {
    static READ_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(512 * 1024));
}

pub enum FileBytes {
    Map(Mmap),
    Owned(Vec<u8>),
}

impl FileBytes {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            FileBytes::Map(m) => m,
            FileBytes::Owned(v) => v,
        }
    }
}

pub fn read_file(path: &Path) -> io::Result<FileBytes> {
    read_opened(File::open(path)?)
}

pub fn with_file_bytes<T>(path: &Path, f: impl FnOnce(&[u8]) -> T) -> io::Result<T> {
    with_opened(File::open(path)?, f)
}

#[cfg(unix)]
pub fn with_file_at<T>(
    dir: &File,
    name: &std::ffi::OsStr,
    f: impl FnOnce(&[u8]) -> T,
) -> io::Result<T> {
    with_opened(open_at(dir, name)?, f)
}

#[cfg(not(unix))]
pub fn with_file_at<T>(
    dir_path: &Path,
    name: &std::ffi::OsStr,
    f: impl FnOnce(&[u8]) -> T,
) -> io::Result<T> {
    with_file_bytes(&dir_path.join(name), f)
}

fn read_opened(mut file: File) -> io::Result<FileBytes> {
    READ_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        let n = read_block(&mut file, &mut buf, READ_BLOCK)?;
        if n < READ_BLOCK && !MMAP_ALWAYS.load(Ordering::Relaxed) {
            return Ok(FileBytes::Owned(buf.clone()));
        }
        if mmap_allowed(n) {
            if let Ok(map) = unsafe { Mmap::map(&file) } {
                return Ok(FileBytes::Map(map));
            }
        }
        file.read_to_end(&mut buf)?;
        Ok(FileBytes::Owned(buf.clone()))
    })
}

fn with_opened<T>(mut file: File, f: impl FnOnce(&[u8]) -> T) -> io::Result<T> {
    READ_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        let n = read_block(&mut file, &mut buf, READ_BLOCK)?;
        if n < READ_BLOCK {
            return Ok(f(&buf));
        }
        // Walked files are usually well under a few hundred KiB. Finishing the
        // read avoids an mmap setup on every medium file in a many-file tree.
        file.read_to_end(&mut buf)?;
        Ok(f(&buf))
    })
}

fn read_block(file: &mut File, buf: &mut Vec<u8>, max: usize) -> io::Result<usize> {
    if buf.capacity() < max {
        buf.reserve(max - buf.capacity());
    }
    let mut filled = 0usize;
    while filled < max {
        let spare = buf.spare_capacity_mut();
        if spare.is_empty() {
            buf.reserve(max);
            continue;
        }
        let want = (max - filled).min(spare.len());
        let dst = unsafe { std::slice::from_raw_parts_mut(spare.as_mut_ptr().cast::<u8>(), want) };
        match file.read(dst) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                unsafe {
                    buf.set_len(filled);
                }
                // Regular files return a short read only at EOF. Skipping the
                // trailing read()->0 saves one syscall per small file.
                if n < want {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

#[cfg(unix)]
fn open_at(dir: &File, name: &std::ffi::OsStr) -> io::Result<File> {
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

pub fn mmap_always() -> bool {
    MMAP_ALWAYS.load(Ordering::Relaxed)
}

pub fn looks_binary(data: &[u8]) -> bool {
    let n = data.len().min(64 * 1024);
    memchr::memchr(0, &data[..n]).is_some()
}

/// Positional read that does not move a shared file cursor.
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
            "positional read is not available on this platform",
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
