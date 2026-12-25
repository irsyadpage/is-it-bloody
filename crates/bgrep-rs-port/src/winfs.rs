//! Windows filesystem helpers that follow Blood's PAL: directory listing
//! with `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`,
//! `FindFirstFileW` fallback, handle-relative `NtCreateFile` opens, and
//! volume serial / file index as `(dev, ino)`.

#![cfg(windows)]

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::Path;

const FILE_LIST_DIRECTORY: u32 = 0x0001;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const FILE_TRAVERSE: u32 = 0x0020;
const SYNCHRONIZE: u32 = 0x0010_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const FILE_SHARE_ALL: u32 = 0x0000_0007;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_INFO_ID_BOTH_DIR: u32 = 10;
const ERROR_NO_MORE_FILES: u32 = 18;
const ERROR_HANDLE_EOF: u32 = 38;
const INVALID_HANDLE: RawHandle = -1isize as RawHandle;
const FILE_OPEN: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const STATUS_SUCCESS: i32 = 0;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: RawHandle,
    object_name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut core::ffi::c_void,
    security_quality_of_service: *mut core::ffi::c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: i32,
    information: usize,
}

#[repr(C)]
struct WinFindDataW {
    attributes: u32,
    creation: [u32; 2],
    access: [u32; 2],
    write: [u32; 2],
    size_high: u32,
    size_low: u32,
    reserved0: u32,
    reserved1: u32,
    file_name: [u16; 260],
    alternate: [u16; 14],
}

#[repr(C)]
#[derive(Default)]
struct WinByHandleFileInformation {
    attributes: u32,
    creation: [u32; 2],
    access: [u32; 2],
    write: [u32; 2],
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut core::ffi::c_void,
        disposition: u32,
        flags: u32,
        template: RawHandle,
    ) -> RawHandle;
    fn GetLastError() -> u32;
    fn GetFileInformationByHandle(handle: RawHandle, info: *mut WinByHandleFileInformation) -> i32;
    fn GetFileInformationByHandleEx(
        handle: RawHandle,
        class: u32,
        info: *mut u8,
        size: u32,
    ) -> i32;
    fn FindFirstFileW(name: *const u16, data: *mut WinFindDataW) -> RawHandle;
    fn FindNextFileW(handle: RawHandle, data: *mut WinFindDataW) -> i32;
    fn FindClose(handle: RawHandle) -> i32;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        file_handle: *mut RawHandle,
        desired_access: u32,
        object_attributes: *mut ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        allocation_size: *mut i64,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
        ea_buffer: *mut core::ffi::c_void,
        ea_length: u32,
    ) -> i32;
}

#[derive(Clone, Debug)]
pub struct WinDirent {
    pub name: OsString,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub hidden: bool,
    pub file_id: u64,
}

pub fn wide(path: &Path) -> Vec<u16> {
    let mut w: Vec<u16> = path.as_os_str().encode_wide().collect();
    w.push(0);
    w
}

pub fn open_dir(path: &Path, follow: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    let handle = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE,
            FILE_SHARE_ALL,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

pub fn read_dir_entries(dir: &Path, follow: bool) -> io::Result<Vec<WinDirent>> {
    match open_dir(dir, follow).and_then(|handle| list_by_handle(&handle, dir, follow)) {
        Ok(entries) => Ok(entries),
        Err(_) => find_first_list(dir, follow),
    }
}

fn list_by_handle(dir: &File, dir_path: &Path, follow: bool) -> io::Result<Vec<WinDirent>> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut out = Vec::new();
    let mut restart = true;
    loop {
        let class = if restart {
            restart = false;
            11 // FileIdBothDirectoryRestartInfo
        } else {
            FILE_INFO_ID_BOTH_DIR
        };
        let ok = unsafe {
            GetFileInformationByHandleEx(
                dir.as_raw_handle(),
                class,
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NO_MORE_FILES || err == ERROR_HANDLE_EOF {
                break;
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        parse_id_both(&buf, dir_path, follow, &mut out)?;
    }
    Ok(out)
}

fn parse_id_both(
    buf: &[u8],
    dir_path: &Path,
    follow: bool,
    out: &mut Vec<WinDirent>,
) -> io::Result<()> {
    let mut off = 0usize;
    loop {
        if off + 104 > buf.len() {
            break;
        }
        let next = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        let attrs = u32::from_le_bytes(buf[off + 56..off + 60].try_into().unwrap());
        let name_len = u32::from_le_bytes(buf[off + 60..off + 64].try_into().unwrap()) as usize;
        let file_id = u64::from_le_bytes(buf[off + 96..off + 104].try_into().unwrap());
        let name_off = off + 104;
        if name_off + name_len > buf.len() {
            break;
        }
        let units = name_len / 2;
        let mut wide_name = Vec::with_capacity(units);
        for i in 0..units {
            let at = name_off + i * 2;
            wide_name.push(u16::from_le_bytes([buf[at], buf[at + 1]]));
        }
        let name = OsString::from_wide(&wide_name);
        if name != "." && name != ".." {
            out.push(classify_entry(dir_path, name, attrs, file_id, follow));
        }
        if next == 0 {
            break;
        }
        off += next;
    }
    Ok(())
}

fn classify_entry(
    dir_path: &Path,
    name: OsString,
    attrs: u32,
    file_id: u64,
    follow: bool,
) -> WinDirent {
    let is_symlink = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let hidden = attrs & FILE_ATTRIBUTE_HIDDEN != 0;
    let mut is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
    let mut is_file = !is_dir;
    if is_symlink && follow {
        let path = dir_path.join(&name);
        if let Ok(meta) = fs::metadata(&path) {
            is_dir = meta.is_dir();
            is_file = meta.is_file();
        }
    } else if is_symlink {
        is_file = false;
        is_dir = false;
    }
    WinDirent {
        name,
        is_dir,
        is_file,
        is_symlink,
        hidden,
        file_id,
    }
}

fn find_first_list(dir: &Path, follow: bool) -> io::Result<Vec<WinDirent>> {
    let mut pattern = dir.as_os_str().encode_wide().collect::<Vec<u16>>();
    if !pattern.ends_with(&[b'\\' as u16]) && !pattern.ends_with(&[b'/' as u16]) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);
    let mut data = WinFindDataW {
        attributes: 0,
        creation: [0; 2],
        access: [0; 2],
        write: [0; 2],
        size_high: 0,
        size_low: 0,
        reserved0: 0,
        reserved1: 0,
        file_name: [0; 260],
        alternate: [0; 14],
    };
    let handle = unsafe { FindFirstFileW(pattern.as_ptr(), &mut data) };
    if handle == INVALID_HANDLE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut out = Vec::new();
    loop {
        let end = data
            .file_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.file_name.len());
        let name = OsString::from_wide(&data.file_name[..end]);
        if name != "." && name != ".." {
            out.push(classify_entry(dir, name, data.attributes, 0, follow));
        }
        let more = unsafe { FindNextFileW(handle, &mut data) };
        if more == 0 {
            break;
        }
    }
    unsafe {
        FindClose(handle);
    }
    Ok(out)
}

/// Open `name` relative to an already-open directory handle, matching Blood
/// `NtCreateFile(RootDirectory = dir_handle)`.
pub fn open_at(dir: &File, name: &OsStr, directory: bool, follow: bool) -> io::Result<File> {
    let mut wide_name: Vec<u16> = name.encode_wide().collect();
    if wide_name.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty name"));
    }
    let byte_len = (wide_name.len() * 2) as u16;
    let mut ustr = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: wide_name.as_mut_ptr(),
    };
    let mut oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: dir.as_raw_handle(),
        object_name: &mut ustr,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    let mut handle: RawHandle = std::ptr::null_mut();
    let access = if directory {
        FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE
    } else {
        GENERIC_READ | SYNCHRONIZE
    };
    let mut opts = FILE_SYNCHRONOUS_IO_NONALERT;
    if directory {
        opts |= FILE_DIRECTORY_FILE;
    } else {
        opts |= FILE_NON_DIRECTORY_FILE;
    }
    if !follow {
        opts |= FILE_OPEN_REPARSE_POINT;
    }
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &mut oa,
            &mut iosb,
            std::ptr::null_mut(),
            0,
            FILE_SHARE_ALL,
            FILE_OPEN,
            opts,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != STATUS_SUCCESS || handle.is_null() {
        return open_joined(dir, name, directory, follow);
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn open_joined(dir: &File, name: &OsStr, directory: bool, follow: bool) -> io::Result<File> {
    let parent = final_path(dir)?;
    let path = Path::new(&parent).join(name);
    if directory {
        open_dir(&path, follow)
    } else {
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        if !follow {
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        opts.open(path)
    }
}

fn final_path(file: &File) -> io::Result<OsString> {
    // Fallback path join when NtCreateFile is unavailable.
    let mut buf = vec![0u16; 512];
    extern "system" {
        fn GetFinalPathNameByHandleW(
            handle: RawHandle,
            path: *mut u16,
            len: u32,
            flags: u32,
        ) -> u32;
    }
    let n = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
    };
    if n == 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize >= buf.len() {
        buf.resize(n as usize + 1, 0);
        let n = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
        };
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        buf.truncate(n as usize);
    } else {
        buf.truncate(n as usize);
    }
    let mut s = OsString::from_wide(&buf);
    if let Some(stripped) = s.to_string_lossy().strip_prefix(r"\\?\") {
        s = OsString::from(stripped);
    }
    Ok(s)
}

pub fn volume_and_index(path: &Path) -> io::Result<(u64, u64)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    volume_and_index_handle(&file)
}

pub fn volume_and_index_handle(file: &File) -> io::Result<(u64, u64)> {
    let mut info = WinByHandleFileInformation::default();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        info.volume_serial as u64,
        ((info.file_index_high as u64) << 32) | info.file_index_low as u64,
    ))
}

pub fn is_hidden_name(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}
