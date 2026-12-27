//! `-z` / `--search-zip` decompression for the formats Blood supports.
//!
//! gzip and zstd decode in process and hand the searcher 64 KiB chunks.
//! bzip2, xz, lz4, and compress spawn the same system tools Blood uses on
//! Unix. On Windows a walked archive of those formats reports `ToolRequired`
//! instead of spawning.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};

pub const STREAM_CHUNK: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Gzip,
    Zstd,
    Bzip2,
    Xz,
    Lz4,
    Compress,
}

pub fn looks_compressed(path: &Path, head: &[u8]) -> bool {
    detect(path, head).is_some()
}

pub fn has_compression_magic(head: &[u8]) -> bool {
    head.starts_with(&[0x1f, 0x8b])
        || head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
        || head.starts_with(b"BZh")
        || head.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00])
        || head.starts_with(&[0x04, 0x22, 0x4d, 0x18])
        || head.starts_with(&[0x1f, 0x9d])
}

pub fn decompress_file(path: &Path) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    stream_decoded(path, false, |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

pub fn decompress_bytes(path: &Path, data: &[u8]) -> Result<Vec<u8>, String> {
    match detect(path, data) {
        Some(Kind::Gzip) => inflate_gzip(data),
        Some(Kind::Zstd) => inflate_zstd(data),
        Some(kind) if is_tool(kind) => tool_or_err(path, data, tool_argv(kind), false),
        Some(_) => Ok(data.to_vec()),
        None => Ok(data.to_vec()),
    }
}

/// Decode `path` and invoke `sink` with each decoded chunk of at most 64 KiB.
pub fn stream_decoded(
    path: &Path,
    walked: bool,
    sink: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    stream_decoded_file(path, file, walked, sink)
}

pub fn stream_decoded_file(
    path: &Path,
    mut file: File,
    walked: bool,
    mut sink: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut head = [0u8; 16];
    let n = file.read(&mut head).map_err(|e| format!("{}: {e}", path.display()))?;
    let kind = detect(path, &head[..n]);
    match kind {
        Some(Kind::Gzip) => stream_gzip(path, file, &head[..n], &mut sink),
        Some(Kind::Zstd) => stream_zstd(path, file, &head[..n], &mut sink),
        Some(kind) if is_tool(kind) => {
            if walked && cfg!(windows) {
                return Err(format!(
                    "{}: this compressed input needs a file path",
                    path.display()
                ));
            }
            stream_tool(path, kind, &mut sink)
        }
        _ => {
            if n > 0 {
                sink(&head[..n])?;
            }
            let mut buf = vec![0u8; STREAM_CHUNK];
            loop {
                let got = file
                    .read(&mut buf)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                if got == 0 {
                    break;
                }
                sink(&buf[..got])?;
            }
            Ok(())
        }
    }
}

fn is_tool(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Bzip2 | Kind::Xz | Kind::Lz4 | Kind::Compress
    )
}

fn tool_argv(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Bzip2 => &["bzip2", "-dc"],
        Kind::Xz => &["xz", "-dc"],
        Kind::Lz4 => &["lz4", "-dc"],
        Kind::Compress => &["gzip", "-dc"],
        _ => &[],
    }
}

fn detect(path: &Path, head: &[u8]) -> Option<Kind> {
    if head.starts_with(&[0x1f, 0x8b]) {
        return Some(Kind::Gzip);
    }
    if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return Some(Kind::Zstd);
    }
    if head.starts_with(b"BZh") {
        return Some(Kind::Bzip2);
    }
    if head.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        return Some(Kind::Xz);
    }
    if head.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
        return Some(Kind::Lz4);
    }
    if head.starts_with(&[0x1f, 0x9d]) {
        return Some(Kind::Compress);
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".gz") || name.ends_with(".tgz") {
        Some(Kind::Gzip)
    } else if name.ends_with(".zst") || name.ends_with(".zstd") {
        Some(Kind::Zstd)
    } else if name.ends_with(".bz2") || name.ends_with(".tbz2") {
        Some(Kind::Bzip2)
    } else if name.ends_with(".xz") || name.ends_with(".txz") {
        Some(Kind::Xz)
    } else if name.ends_with(".lz4") {
        Some(Kind::Lz4)
    } else if name.ends_with(".z") {
        Some(Kind::Compress)
    } else {
        None
    }
}

fn stream_gzip(
    path: &Path,
    file: File,
    head: &[u8],
    sink: &mut impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    use std::io::Cursor;
    let chained = Cursor::new(head.to_vec()).chain(file);
    let mut dec = flate2::read::GzDecoder::new(chained);
    pump_reader(path, &mut dec, sink)
}

fn stream_zstd(
    path: &Path,
    file: File,
    head: &[u8],
    sink: &mut impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    use std::io::Cursor;
    let chained = Cursor::new(head.to_vec()).chain(file);
    let mut dec = zstd::stream::read::Decoder::new(chained).map_err(|e| format!("zstd: {e}"))?;
    pump_reader(path, &mut dec, sink)
}

fn pump_reader(
    path: &Path,
    reader: &mut impl Read,
    sink: &mut impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut buf = vec![0u8; STREAM_CHUNK];
    loop {
        let got = reader
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if got == 0 {
            break;
        }
        sink(&buf[..got])?;
    }
    Ok(())
}

fn stream_tool(
    path: &Path,
    kind: Kind,
    sink: &mut impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let argv = tool_argv(kind);
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..])
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| format!("{}: compression tool {} is missing", path.display(), argv[0]))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{}: {} failed", path.display(), argv[0]))?;
    pump_reader(path, &mut stdout, sink)?;
    let status = child
        .wait()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !status.success() {
        return Err(format!("{}: {} failed", path.display(), argv[0]));
    }
    Ok(())
}

fn inflate_gzip(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut dec = flate2::read::GzDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| format!("gzip: {e}"))?;
    Ok(out)
}

fn inflate_zstd(data: &[u8]) -> Result<Vec<u8>, String> {
    zstd::stream::decode_all(data).map_err(|e| format!("zstd: {e}"))
}

fn tool_or_err(path: &Path, data: &[u8], argv: &[&str], walked: bool) -> Result<Vec<u8>, String> {
    if walked && cfg!(windows) {
        return Err(format!(
            "{}: this compressed input needs a file path",
            path.display()
        ));
    }
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|_| format!("{}: compression tool {} is missing", path.display(), argv[0]))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(data);
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !out.status.success() {
        return Err(format!("{}: {} failed", path.display(), argv[0]));
    }
    Ok(out.stdout)
}

/// Search a compressed file by feeding decoded 64 KiB chunks through `on_chunk`.
pub fn search_zip_stream(
    path: &Path,
    walked: bool,
    mut on_chunk: impl FnMut(&[u8], bool) -> Result<(), String>,
) -> Result<(), String> {
    let mut carry = Vec::new();
    stream_decoded(path, walked, |chunk| {
        carry.extend_from_slice(chunk);
        let cut = match memchr::memrchr(b'\n', &carry) {
            Some(i) => i + 1,
            None => 0,
        };
        if cut > 0 {
            on_chunk(&carry[..cut], false)?;
            carry.drain(..cut);
        }
        Ok(())
    })?;
    if !carry.is_empty() {
        on_chunk(&carry, true)?;
    } else {
        on_chunk(&[], true)?;
    }
    Ok(())
}

#[allow(dead_code)]
fn _io_marker(_: io::Error) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn gzip_roundtrip_detects_and_decodes() {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(b"hello zip\n").unwrap();
        let gz = enc.finish().unwrap();
        let path = std::path::Path::new("x.gz");
        assert!(looks_compressed(path, &gz));
        assert_eq!(decompress_bytes(path, &gz).unwrap(), b"hello zip\n");
    }

    #[test]
    fn gzip_streams_in_bounded_chunks() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!(
            "bgrep-zip-stream-{}.gz",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut payload = Vec::new();
        for i in 0..4000 {
            payload.extend_from_slice(format!("line {i} NEEDLE\n").as_bytes());
        }
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&payload).unwrap();
        std::fs::write(&path, enc.finish().unwrap()).unwrap();
        let mut chunks = 0usize;
        let mut max = 0usize;
        let mut total = 0usize;
        stream_decoded(&path, false, |chunk| {
            chunks += 1;
            max = max.max(chunk.len());
            total += chunk.len();
            Ok(())
        })
        .unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(total, payload.len());
        assert!(chunks >= 1);
        assert!(max <= STREAM_CHUNK);
        assert!(payload.len() > STREAM_CHUNK);
        assert!(chunks > 1, "decoded gzip should arrive in more than one 64 KiB chunk");
    }
}
