//! Query disk space on the target database volume before writing snapshots.
//! Use space available to the caller, including quota limits.
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", target_pointer_width = "64")
))]
use std::io::ErrorKind;
use std::path::Path;

#[cfg(windows)]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            path: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let path: Vec<_> = directory.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    // SAFETY: the UTF-16 path is terminated, the output lives through the call, other outputs are optional.
    if unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, null_mut(), null_mut()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    use std::ffi::{CString, c_char, c_int, c_ulong};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Statvfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u64,
        f_bfree: u64,
        f_bavail: u64,
        f_files: u64,
        f_ffree: u64,
        f_favail: u64,
        f_fsid: c_ulong,
        f_flag: c_ulong,
        f_namemax: c_ulong,
        _spare: [u64; 16],
    }

    unsafe extern "C" {
        fn statvfs(path: *const c_char, buf: *mut Statvfs) -> c_int;
    }

    let c_path = CString::new(directory.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL byte in backup path"))?;
    let mut buf = std::mem::MaybeUninit::<Statvfs>::zeroed();
    // SAFETY: c_path is NUL-terminated and buf is writable and over-provisioned for statvfs.
    if unsafe { statvfs(c_path.as_ptr(), buf.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized all POSIX statvfs fields.
    let stat = unsafe { buf.assume_init() };
    let unit = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Ok(stat.f_bavail.saturating_mul(unit))
}

#[cfg(target_os = "macos")]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    use std::ffi::{CString, c_char, c_int, c_ulong};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Statvfs {
        f_bsize: c_ulong,
        f_frsize: c_ulong,
        f_blocks: u32,
        f_bfree: u32,
        f_bavail: u32,
        f_files: u32,
        f_ffree: u32,
        f_favail: u32,
        f_fsid: c_ulong,
        f_flag: c_ulong,
        f_namemax: c_ulong,
        _spare: [u64; 8],
    }

    unsafe extern "C" {
        fn statvfs(path: *const c_char, buf: *mut Statvfs) -> c_int;
    }

    let c_path = CString::new(directory.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidInput, "NUL byte in backup path"))?;
    let mut buf = std::mem::MaybeUninit::<Statvfs>::zeroed();
    // SAFETY: c_path is NUL-terminated and buf is writable and matches Darwin struct statvfs.
    if unsafe { statvfs(c_path.as_ptr(), buf.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized all Darwin statvfs fields.
    let stat = unsafe { buf.assume_init() };
    let unit = if stat.f_frsize > 0 {
        stat.f_frsize
    } else {
        stat.f_bsize
    };
    Ok(u64::from(stat.f_bavail).saturating_mul(unit))
}

#[cfg(not(any(
    windows,
    all(target_os = "linux", target_pointer_width = "64"),
    target_os = "macos"
)))]
pub(crate) fn available_space(directory: &Path) -> std::io::Result<u64> {
    let output = std::process::Command::new("df")
        .env("LC_ALL", "C")
        .arg("-Pk")
        .arg(directory)
        .output()?;
    if output.status.success()
        && let Some(blocks) = String::from_utf8_lossy(&output.stdout)
            .lines()
            .nth(1)
            .and_then(|line| line.split_whitespace().nth(3))
            .and_then(|field| field.parse::<u64>().ok())
    {
        return Ok(blocks.saturating_mul(1024));
    }
    Err(std::io::Error::other(
        "cannot determine free disk space for backup",
    ))
}
