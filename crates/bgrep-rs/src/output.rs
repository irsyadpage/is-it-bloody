//! Ripgrep-compatible stdout formatting.
//!
//! Output is collected in a buffer and flushed in large chunks so a
//! multi-threaded walk does not take the stdout lock for every line.

use std::io::{self, Write};

const FLUSH_AT: usize = 256 * 1024;

#[derive(Clone)]
pub struct Printer {
    pub line_number: bool,
    pub with_filename: bool,
    pub quiet: bool,
}

pub struct OutBuf {
    buf: Vec<u8>,
    line_buffered: bool,
}

impl OutBuf {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(64 * 1024),
            line_buffered: false,
        }
    }

    pub fn set_line_buffered(&mut self, on: bool) {
        self.line_buffered = on;
    }

    pub fn write_line(
        &mut self,
        with_filename: bool,
        path: &str,
        line_number: bool,
        number: u64,
        line: &[u8],
    ) {
        if with_filename {
            self.buf.extend_from_slice(path.as_bytes());
            self.buf.push(b':');
        }
        if line_number {
            push_u64(&mut self.buf, number);
            self.buf.push(b':');
        }
        self.buf.extend_from_slice(line);
        self.buf.push(b'\n');
    }

    pub fn write_count(&mut self, with_filename: bool, path: &str, count: u64) {
        if with_filename {
            self.buf.extend_from_slice(path.as_bytes());
            self.buf.push(b':');
        }
        push_u64(&mut self.buf, count);
        self.buf.push(b'\n');
    }

    pub fn write_path_line(&mut self, path: &str) {
        self.buf.extend_from_slice(path.as_bytes());
        self.buf.push(b'\n');
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn buf_mut(&mut self) -> &mut Vec<u8> {
        &mut self.buf
    }

    pub fn extend(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn push_byte(&mut self, b: u8) {
        self.buf.push(b);
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn take(&mut self) -> Vec<u8> {
        let mut next = Vec::with_capacity(self.buf.capacity().max(FLUSH_AT));
        std::mem::swap(&mut self.buf, &mut next);
        next
    }

    pub fn flush_to<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        if !self.buf.is_empty() {
            out.write_all(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }

    pub fn maybe_flush<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        if self.line_buffered || self.buf.len() >= FLUSH_AT {
            self.flush_to(out)?;
            if self.line_buffered {
                out.flush()?;
            }
        }
        Ok(())
    }
}

fn push_u64(buf: &mut Vec<u8>, mut n: u64) {
    if n == 0 {
        buf.push(b'0');
        return;
    }
    let mut tmp = [0u8; 20];
    let mut i = 20;
    while n > 0 {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    buf.extend_from_slice(&tmp[i..]);
}
