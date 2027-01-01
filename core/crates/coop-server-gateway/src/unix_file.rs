//! Pin Unix file access to the target ABI's flags. Nonblocking opens also
//! prevent a raced FIFO from stalling verification of the opened handle.
use rustix::fs::{Mode, OFlags, openat};
use std::{fs::File, io, os::fd::AsFd, path::Path};

pub(crate) fn open_nofollow(dir: impl AsFd, path: &Path, flags: OFlags) -> io::Result<File> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = openat(dir, path, flags, Mode::from_raw_mode(0o666))?;
    Ok(fd.into())
}
