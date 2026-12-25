//! Directory listing. On Unix this opens a directory fd and reads entries
//! with `getdents64` (Linux) or `fdopendir`/`readdir` (other Unix), then
//! classifies children with `fstatat`. Windows lists with
//! `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`, matching Blood,
//! and falls back to `FindFirstFileW` / `FindNextFileW`.

use std::ffi::OsString;
#[cfg(unix)]
use std::fs;
use std::io;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Dirent {
    pub name: OsString,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub hidden: bool,
    pub file_id: u64,
}

pub fn read_dir_entries(dir: &Path, follow: bool) -> io::Result<Vec<Dirent>> {
    #[cfg(unix)]
    {
        unix_read_dir(dir, follow)
    }
    #[cfg(not(unix))]
    {
        windows_read_dir(dir, follow)
    }
}

#[cfg(not(unix))]
fn windows_read_dir(dir: &Path, follow: bool) -> io::Result<Vec<Dirent>> {
    let entries = crate::winfs::read_dir_entries(dir, follow)?;
    Ok(entries
        .into_iter()
        .map(|e| Dirent {
            hidden: e.hidden || crate::winfs::is_hidden_name(&e.name),
            name: e.name,
            is_dir: e.is_dir,
            is_file: e.is_file,
            is_symlink: e.is_symlink,
            file_id: e.file_id,
        })
        .collect())
}

#[cfg(unix)]
fn unix_read_dir(dir: &Path, follow: bool) -> io::Result<Vec<Dirent>> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    let c_dir = path_cstring(dir)?;
    let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY
        | if follow { 0 } else { libc::O_NOFOLLOW };
    let fd = unsafe { libc::open(c_dir.as_ptr(), flags) };
    let fd = if fd < 0 && !follow {
        // A search root that is itself a symlink still needs to be listed when
        // the caller asked not to follow children; retry without O_NOFOLLOW
        // only for the directory open of an explicit path.
        unsafe { libc::open(c_dir.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY) }
    } else {
        fd
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dir_file = unsafe { fs::File::from_raw_fd(fd) };
    let names = read_names(dir_file.as_raw_fd())?;
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        if name.as_os_str().as_bytes() == b"." || name.as_os_str().as_bytes() == b".." {
            continue;
        }
        let (is_dir, is_file, is_symlink) = classify_at(dir_file.as_raw_fd(), &name, follow)?;
        let hidden = name.to_string_lossy().starts_with('.');
        out.push(Dirent {
            name,
            is_dir,
            is_file,
            is_symlink,
            hidden,
            file_id: 0,
        });
    }
    Ok(out)
}

#[cfg(unix)]
fn path_cstring(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

#[cfg(unix)]
fn name_cstring(name: &OsString) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
}

#[cfg(all(unix, target_os = "linux"))]
fn read_names(fd: libc::c_int) -> io::Result<Vec<OsString>> {
    use std::os::unix::ffi::OsStringExt;

    let mut buf = vec![0u8; 32 * 1024];
    let mut names = Vec::new();
    loop {
        let n = unsafe {
            libc::syscall(
                libc::SYS_getdents64,
                fd,
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n == 0 {
            break;
        }
        let mut off = 0usize;
        let n = n as usize;
        while off + 19 <= n {
            let reclen = u16::from_le_bytes([buf[off + 16], buf[off + 17]]) as usize;
            if reclen < 19 || off + reclen > n {
                break;
            }
            let name_bytes = &buf[off + 19..off + reclen];
            let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
            if end > 0 {
                names.push(OsString::from_vec(name_bytes[..end].to_vec()));
            }
            off += reclen;
        }
    }
    Ok(names)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn read_names(fd: libc::c_int) -> io::Result<Vec<OsString>> {
    use std::os::unix::ffi::OsStrExt;

    let dup = unsafe { libc::dup(fd) };
    if dup < 0 {
        return Err(io::Error::last_os_error());
    }
    let dirp = unsafe { libc::fdopendir(dup) };
    if dirp.is_null() {
        unsafe { libc::close(dup) };
        return Err(io::Error::last_os_error());
    }
    let mut names = Vec::new();
    loop {
        unsafe {
            *libc::__error() = 0;
        }
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        names.push(OsString::from(std::ffi::OsStr::from_bytes(name.to_bytes())));
    }
    unsafe { libc::closedir(dirp) };
    Ok(names)
}

#[cfg(unix)]
fn classify_at(dirfd: libc::c_int, name: &OsString, follow: bool) -> io::Result<(bool, bool, bool)> {
    let c_name = name_cstring(name)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    let rc = unsafe { libc::fstatat(dirfd, c_name.as_ptr(), &mut st, flags) };
    if rc < 0 {
        // Broken symlink or race: keep the entry visible as a non-file so the
        // walker can skip it without dropping a later live file of another name.
        return Ok((false, false, true));
    }
    let mode = st.st_mode & libc::S_IFMT;
    let is_symlink = mode == libc::S_IFLNK;
    if is_symlink && follow {
        let mut followed: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(dirfd, c_name.as_ptr(), &mut followed, 0) } == 0 {
            let fmode = followed.st_mode & libc::S_IFMT;
            return Ok((fmode == libc::S_IFDIR, fmode == libc::S_IFREG, true));
        }
    }
    Ok((mode == libc::S_IFDIR, mode == libc::S_IFREG, is_symlink))
}

/// Open a child directory relative to `parent` with `openat` when possible.
#[cfg(unix)]
pub fn open_dir_at(parent: &fs::File, name: &OsString, follow: bool) -> io::Result<fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};

    let c_name = name_cstring(name)?;
    let mut flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY;
    if !follow {
        flags |= libc::O_NOFOLLOW;
    }
    let fd = unsafe { libc::openat(parent.as_raw_fd(), c_name.as_ptr(), flags) };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { fs::File::from_raw_fd(fd) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch() -> std::path::PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("bgrep-dirent-{n}"));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn listing_finds_regular_files_and_subdirs() {
        let root = scratch();
        fs::write(root.join("a.txt"), b"a\n").unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("sub").join("b.txt"), b"b\n").unwrap();
        let ents = read_dir_entries(&root, false).unwrap();
        let mut names: Vec<_> = ents.iter().map(|e| e.name.to_string_lossy().into_owned()).collect();
        names.sort();
        assert!(names.contains(&"a.txt".to_string()));
        assert!(names.contains(&"sub".to_string()));
        let a = ents.iter().find(|e| e.name == "a.txt").unwrap();
        let sub = ents.iter().find(|e| e.name == "sub").unwrap();
        assert!(a.is_file && !a.is_dir);
        assert!(sub.is_dir && !sub.is_file);
        let _ = fs::remove_dir_all(&root);
    }
}
