use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use memmap2::Mmap;

thread_local! {
    static READ_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(128 * 1024));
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
    let mut file = File::open(path)?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len >= 64 * 1024 {
        if let Ok(map) = unsafe { Mmap::map(&file) } {
            return Ok(FileBytes::Map(map));
        }
    }
    let mut buf = Vec::with_capacity(len as usize);
    file.read_to_end(&mut buf)?;
    Ok(FileBytes::Owned(buf))
}

pub fn with_file_bytes<T>(path: &Path, f: impl FnOnce(&[u8]) -> T) -> io::Result<T> {
    let mut file = File::open(path)?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len >= 64 * 1024 {
        if let Ok(map) = unsafe { Mmap::map(&file) } {
            return Ok(f(&map));
        }
    }
    READ_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        if buf.capacity() < len as usize {
            buf.reserve(len as usize);
        }
        file.read_to_end(&mut buf)?;
        Ok(f(&buf))
    })
}

pub fn looks_binary(data: &[u8]) -> bool {
    let n = data.len().min(64 * 1024);
    memchr::memchr(0, &data[..n]).is_some()
}
