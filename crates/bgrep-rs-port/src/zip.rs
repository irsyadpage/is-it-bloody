//! `-z` / `--search-zip` decompression for the formats Blood supports.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

pub fn looks_compressed(path: &Path, head: &[u8]) -> bool {
    detect(path, head).is_some()
}

pub fn decompress_file(path: &Path) -> Result<Vec<u8>, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    decompress_bytes(path, &data)
}

pub fn decompress_bytes(path: &Path, data: &[u8]) -> Result<Vec<u8>, String> {
    match detect(path, data) {
        Some(Kind::Gzip) => inflate_gzip(data),
        Some(Kind::Zstd) => inflate_zstd(data),
        Some(Kind::Bzip2) => tool_or_err(path, data, &["bzip2", "-dc"]),
        Some(Kind::Xz) => tool_or_err(path, data, &["xz", "-dc"]),
        Some(Kind::Lz4) => tool_or_err(path, data, &["lz4", "-dc"]),
        Some(Kind::Compress) => tool_or_err(path, data, &["gzip", "-dc"]),
        None => Ok(data.to_vec()),
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Gzip,
    Zstd,
    Bzip2,
    Xz,
    Lz4,
    Compress,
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

fn tool_or_err(path: &Path, data: &[u8], argv: &[&str]) -> Result<Vec<u8>, String> {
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
