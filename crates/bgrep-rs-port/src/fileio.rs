//! File reads that follow Blood `bgrep`.
//!
//! The first read is 64 KiB. Medium files are finished into a reused buffer.
//! Walked files larger than 256 KiB stream in 256 KiB chunks. Files of 2 MiB
//! or more can be counted with parallel `pread`. There is no memory mapping.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read};
#[cfg(not(unix))]
use std::io::{Seek, SeekFrom};
use std::path::Path;

pub const READ_BLOCK: usize = 64 * 1024;
pub const CHUNK: usize = 256 * 1024;
pub const HUGE: u64 = 2 * 1024 * 1024;
pub const WALKED_WHOLE_MAX: u64 = 256 * 1024;

thread_local! {
    static READ_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(CHUNK));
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

pub fn read_prefix(file: &mut File, buf: &mut Vec<u8>, max: usize) -> io::Result<usize> {
    buf.clear();
    read_block(file, buf, max)
}

pub fn read_more(file: &mut File, buf: &mut Vec<u8>) -> io::Result<usize> {
    let start = buf.len();
    let mut tmp = [0u8; CHUNK];
    loop {
        match file.read(&mut tmp) {
            Ok(0) => return Ok(buf.len() - start),
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if n < tmp.len() {
                    return Ok(buf.len() - start);
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

pub fn with_read_buf<T>(f: impl FnOnce(&mut Vec<u8>) -> T) -> T {
    READ_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        f(&mut buf)
    })
}

pub fn pread_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_at(buf, offset)
    }
    #[cfg(not(unix))]
    {
        let mut file = file.try_clone()?;
        file.seek(SeekFrom::Start(offset))?;
        file.read(buf)
    }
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

pub fn looks_binary(data: &[u8]) -> bool {
    let n = data.len().min(READ_BLOCK);
    memchr::memchr(0, &data[..n]).is_some()
}
