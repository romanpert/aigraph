//! mtime and size of a path without opening it. The freshness gate stats every indexed file
//! on every read; on Windows a normal stat opens and closes each one, which is most of the
//! cost of a query. `GetFileInformationByName` (Windows 11 24H2) asks the file system by
//! name: about four times faster, and it reads the file's own record. (A directory listing
//! is as fast, but its entries may lag behind for hard links and files still open.)
//!
//! `None` means "use a normal stat": not available, a link, or any error.

use std::path::Path;

#[cfg(not(windows))]
pub fn quick_stat(_: &Path) -> Option<(i64, i64)> {
    None // `lstat` opens nothing: already quick
}

/// `(mtime in ns since 1970, size)`, the same values `std::fs::symlink_metadata` gives
/// (size 0 for a directory).
#[cfg(windows)]
pub fn quick_stat(path: &Path) -> Option<(i64, i64)> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;

    /// `FILE_STAT_BASIC_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct Info {
        file_id: i64,
        creation: i64,
        access: i64,
        write: i64,
        change: i64,
        allocation: i64,
        end_of_file: i64,
        attributes: u32,
        reparse_tag: u32,
        links: u32,
        device_type: u32,
        device_characteristics: u32,
        reserved: u32,
        volume: i64,
        file_id_128: [u8; 16],
    }
    const FILE_STAT_BASIC_BY_NAME: i32 = 3;
    const REPARSE_POINT: u32 = 0x400;
    const DIRECTORY: u32 = 0x10;
    /// 1601 to 1970, in units of 100 ns.
    const EPOCH: i64 = 116_444_736_000_000_000;
    type ByName = unsafe extern "system" fn(*const u16, i32, *mut c_void, u32) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
    }
    static BY_NAME: OnceLock<Option<ByName>> = OnceLock::new();
    let by_name = (*BY_NAME.get_or_init(|| {
        let dll: Vec<u16> = "kernelbase.dll\0".encode_utf16().collect();
        // SAFETY: both names are NUL-terminated; kernelbase is loaded in every process, and
        // the function, when it exists, has exactly this signature.
        unsafe {
            let module = GetModuleHandleW(dll.as_ptr());
            if module.is_null() {
                return None;
            }
            let f = GetProcAddress(module, c"GetFileInformationByName".as_ptr());
            (!f.is_null()).then(|| std::mem::transmute::<*mut c_void, ByName>(f))
        }
    }))?;

    let slash = |c: u16| if c == u16::from(b'/') { u16::from(b'\\') } else { c };
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().map(slash).collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    let mut info = Info::default();
    // SAFETY: `wide` is NUL-terminated and `info` is writable for the size given.
    let ok = unsafe {
        by_name(wide.as_ptr(), FILE_STAT_BASIC_BY_NAME, (&raw mut info).cast(), std::mem::size_of::<Info>() as u32)
    };
    if ok == 0 || info.attributes & REPARSE_POINT != 0 {
        return None;
    }
    let size = if info.attributes & DIRECTORY != 0 { 0 } else { info.end_of_file };
    Some((info.write.checked_sub(EPOCH)?.checked_mul(100)?, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrees_with_a_normal_stat() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ñ a.txt");
        std::fs::write(&file, "hello").unwrap();
        let link = dir.path().join("second name");
        std::fs::hard_link(&file, &link).unwrap();
        std::fs::write(&file, "written through the first name").unwrap();
        for p in [&file, &link] {
            let m = std::fs::symlink_metadata(p).unwrap();
            if let Some(got) = quick_stat(p) {
                assert_eq!(got, (crate::index::mtime_ns(&m), m.len() as i64), "{p:?}");
            }
        }
        if let Some((mtime, _)) = quick_stat(dir.path()) {
            assert_eq!(mtime, crate::index::mtime_ns(&std::fs::metadata(dir.path()).unwrap()));
        }
        assert_eq!(quick_stat(&dir.path().join("missing")), None);
    }
}
