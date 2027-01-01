//! Create Windows directory junctions directly through the reparse point API.
use std::ffi::c_void;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::path::{Component, Path, Prefix};
use std::{fs, io, ptr};

const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xa000_0003;
const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00a4;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        handle: *mut c_void,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

fn mount_point(target: &Path) -> io::Result<Vec<u8>> {
    // Known shared directories may not exist yet, so resolve lexically.
    let target = std::path::absolute(target)?;
    let Some(Component::Prefix(prefix)) = target.components().next() else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let skip = match prefix.kind() {
        Prefix::Disk(_) => 0,
        Prefix::VerbatimDisk(_) => 4,
        _ => return Err(io::Error::from(io::ErrorKind::InvalidInput)),
    };
    let print: Vec<_> = target.as_os_str().encode_wide().skip(skip).collect();
    let substitute: Vec<_> = r"\??\"
        .encode_utf16()
        .chain(print.iter().copied())
        .collect();
    // REPARSE_DATA_BUFFER uses byte offsets from PathBuffer, excluding NULs from name lengths.
    let size = 16 + (substitute.len() + print.len() + 2) * 2;
    if size > 16 * 1024 || print.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut buffer = Vec::with_capacity(size);
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    let substitute_len = (substitute.len() * 2) as u16;
    let print_len = (print.len() * 2) as u16;
    let fields = [
        (size - 8) as u16,
        0,
        0,
        substitute_len,
        substitute_len + 2,
        print_len,
    ];
    buffer.extend(fields.into_iter().flat_map(u16::to_le_bytes));
    for name in [substitute, print] {
        buffer.extend(name.into_iter().chain([0]).flat_map(u16::to_le_bytes));
    }
    Ok(buffer)
}

pub(super) fn create_directory_link(target: &Path, link: &Path) -> io::Result<()> {
    let buffer = mount_point(target)?;
    fs::create_dir(link)?;
    let result = set_mount_point(link, &buffer);
    if result.is_err() {
        let _ = fs::remove_dir(link);
    }
    result
}

fn set_mount_point(link: &Path, buffer: &[u8]) -> io::Result<()> {
    let directory = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(link)?;
    let mut returned = 0;
    // SAFETY: synchronous call with a live directory handle and a bounded mount-point buffer.
    let ok = unsafe {
        DeviceIoControl(
            directory.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            buffer.len() as u32,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
