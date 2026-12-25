//! @layer L1
//! @purpose Create anonymous pipes with inheritance disabled at creation.
//! @invariants The standalone raw write end transfers ownership to the caller.
//! @public-surface AnonymousPipePair, create_noninheritable_pipe_pair

use std::{fs::File, io};

use crate::ProcessGuardError;

#[derive(Debug)]
pub struct AnonymousPipePair {
    pub parent_end: File,
    /// Owned by the caller. Close exactly once, including on spawn failure.
    pub child_fd_or_handle: u64,
}

pub fn create_noninheritable_pipe_pair() -> Result<AnonymousPipePair, ProcessGuardError> {
    let (parent_end, child) = open()?;
    #[cfg(windows)]
    let child_fd_or_handle = std::os::windows::io::IntoRawHandle::into_raw_handle(child) as u64;
    #[cfg(unix)]
    let child_fd_or_handle = std::os::fd::IntoRawFd::into_raw_fd(child) as u64;
    Ok(AnonymousPipePair {
        parent_end,
        child_fd_or_handle,
    })
}

#[cfg(unix)]
pub(super) fn raw(file: &File) -> u64 {
    std::os::fd::AsRawFd::as_raw_fd(file) as u64
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn open() -> io::Result<(File, File)> {
    use std::os::fd::FromRawFd;
    const O_CLOEXEC: i32 = 0o2_000_000;
    unsafe extern "C" {
        fn pipe2(fds: *mut i32, flags: i32) -> i32;
    }
    let mut fds = [-1; 2];
    // SAFETY: pipe2 writes exactly two descriptors on success.
    if unsafe { pipe2(fds.as_mut_ptr(), O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both fresh descriptors are transferred once to File.
    Ok(unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) })
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
pub(super) fn open() -> io::Result<(File, File)> {
    use std::os::fd::OwnedFd;
    let (reader, writer) = io::pipe()?;
    Ok((OwnedFd::from(reader).into(), OwnedFd::from(writer).into()))
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use std::ptr::null_mut;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            read: *mut RawHandle,
            write: *mut RawHandle,
            attrs: RawHandle,
            size: u32,
        ) -> i32;
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }

    pub(crate) fn raw(file: &File) -> u64 {
        file.as_raw_handle() as u64
    }

    pub(crate) fn set_inheritance(file: &File, enabled: bool) -> io::Result<()> {
        const HANDLE_FLAG_INHERIT: u32 = 1;
        // SAFETY: file keeps its handle alive during the flag change.
        if unsafe {
            SetHandleInformation(
                file.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                u32::from(enabled),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn open() -> io::Result<(File, File)> {
        let (mut read, mut write) = (null_mut(), null_mut());
        // SAFETY: the output pointers are valid and null security attributes disable inheritance.
        if unsafe { CreatePipe(&mut read, &mut write, null_mut(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: each new handle has one owner, including on flag-setting failure.
        let (reader, writer) =
            unsafe { (File::from_raw_handle(read), File::from_raw_handle(write)) };
        set_inheritance(&reader, false)?;
        Ok((reader, writer))
    }
}

#[cfg(windows)]
pub(super) use windows::{open, raw, set_inheritance};
