//! Pin the directory chain and verify the opened object before any content I/O.
use super::{Roots, denied, io_error, is_reparse_or_symlink};
use crate::{
    GatewayError,
    mobile_files_fs::{FileIdentity, file_identity_from_open_file},
};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(super) enum Fault {
    Protected,
    NotFile,
    Io(&'static str, io::Error),
}

impl Fault {
    pub(super) fn gateway(self) -> GatewayError {
        match self {
            Self::Io(_, err) => io_error(err),
            Self::Protected | Self::NotFile => denied(),
        }
    }
    pub(super) fn missing(&self) -> bool {
        matches!(self, Self::Io(_, e) if e.kind() == io::ErrorKind::NotFound)
    }
}
type Result<T> = std::result::Result<T, Fault>;

pub(super) struct Directory {
    pub path: PathBuf,
    #[cfg(windows)]
    pins: Vec<File>,
    #[cfg(unix)]
    pin: File,
}

impl Directory {
    pub fn open(path: &Path) -> Result<Self> {
        Self::walk(path, None)
    }

    fn walk(path: &Path, create: Option<&Roots>) -> Result<Self> {
        if !path.is_absolute() {
            return Err(Fault::Protected);
        }
        let mut ancestors = path.ancestors().collect::<Vec<_>>();
        let base = ancestors.pop().ok_or(Fault::Protected)?;
        let mut dir = Self {
            path: base.to_owned(),
            #[cfg(windows)]
            pins: Vec::new(),
            #[cfg(unix)]
            pin: File::open(base).map_err(|e| Fault::Io("realpath-target", e))?,
        };
        for next in ancestors.into_iter().rev() {
            let meta = match fs::symlink_metadata(next) {
                Ok(meta) => meta,
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        && let Some(roots) = create =>
                {
                    let parent = dir
                        .path
                        .canonicalize()
                        .map_err(|e| Fault::Io("realpath-target", e))?;
                    check_write(
                        roots,
                        &parent.join(next.file_name().ok_or(Fault::Protected)?),
                    )?;
                    dir.mkdir(next)
                        .map_err(|e| Fault::Io("make-directory", e))?;
                    fs::symlink_metadata(next).map_err(|e| Fault::Io("stat", e))?
                }
                Err(e) => return Err(Fault::Io("realpath-target", e)),
            };
            if is_reparse_or_symlink(&meta) {
                return Err(Fault::Protected);
            }
            if !meta.is_dir() {
                return Err(Fault::Io(
                    "realpath-target",
                    io::ErrorKind::NotADirectory.into(),
                ));
            }
            dir.pin_child(next)?;
            dir.path = next.to_path_buf();
        }
        dir.path = path
            .canonicalize()
            .map_err(|e| Fault::Io("realpath-target", e))?;
        #[cfg(unix)]
        if dir.path != path {
            return Err(Fault::Protected);
        }
        dir.verify()?;
        Ok(dir)
    }

    pub fn verify(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(&self.path).map_err(|e| Fault::Io("stat", e))?;
            let pin = self.pin.metadata().map_err(|e| Fault::Io("stat", e))?;
            if (meta.dev(), meta.ino()) != (pin.dev(), pin.ino()) {
                return Err(Fault::Protected);
            }
        }
        if self
            .path
            .canonicalize()
            .map_err(|e| Fault::Io("realpath-target", e))?
            != self.path
        {
            return Err(Fault::Protected);
        }
        Ok(())
    }

    pub fn entries(&self) -> super::Result<fs::ReadDir> {
        #[cfg(target_os = "linux")]
        let path = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", self.pin.as_raw_fd()))
        };
        #[cfg(not(target_os = "linux"))]
        let path = &self.path;
        let entries = fs::read_dir(path).map_err(io_error)?;
        self.verify().map_err(Fault::gateway)?;
        Ok(entries)
    }
}

#[cfg(windows)]
impl Directory {
    fn mkdir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn pin_child(&mut self, path: &Path) -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        // No delete/write sharing while the child is resolved. Open the reparse
        // point itself, including mount points that aren't symlinks.
        let pin = fs::OpenOptions::new()
            .access_mode(0x80) // FILE_READ_ATTRIBUTES
            .share_mode(1)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(path)
            .map_err(|e| Fault::Io("realpath-target", e))?;
        let meta = pin.metadata().map_err(|e| Fault::Io("stat", e))?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(Fault::Protected);
        }
        self.pins.push(pin);
        Ok(())
    }

    fn open_child(&self, path: &Path, write: bool, create: bool) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .write(write)
            .create_new(create)
            .share_mode(3)
            .custom_flags(0x0020_0000)
            .open(path)
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use crate::unix_file::open_nofollow;
    use rustix::fs::{Mode, OFlags, mkdirat};

    // Only the last component is resolved relative to the pinned parent.
    fn leaf(path: &Path) -> io::Result<&Path> {
        path.file_name()
            .map(Path::new)
            .ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }

    impl Directory {
        pub(super) fn mkdir(&self, path: &Path) -> io::Result<()> {
            mkdirat(&self.pin, leaf(path)?, Mode::from_raw_mode(0o777))?;
            Ok(())
        }

        pub(super) fn pin_child(&mut self, path: &Path) -> Result<()> {
            let name = leaf(path).map_err(|e| Fault::Io("realpath-target", e))?;
            self.pin = open_nofollow(&self.pin, name, OFlags::RDONLY | OFlags::DIRECTORY)
                .map_err(|e| Fault::Io("realpath-target", e))?;
            Ok(())
        }

        pub(super) fn open_child(
            &self,
            path: &Path,
            write: bool,
            create: bool,
        ) -> io::Result<File> {
            let mut flags = if write { OFlags::RDWR } else { OFlags::RDONLY };
            if create {
                flags |= OFlags::CREATE | OFlags::EXCL;
            }
            open_nofollow(&self.pin, leaf(path)?, flags)
        }
    }
}

pub(super) struct Regular {
    pub file: File,
    pub path: PathBuf,
    pub id: FileIdentity,
    parent: Directory,
}

fn identity(file: &File, path: &Path) -> Result<FileIdentity> {
    let meta = file.metadata().map_err(|e| Fault::Io("stat", e))?;
    if is_reparse_or_symlink(&meta) {
        return Err(Fault::Protected);
    }
    if !meta.is_file() {
        return Err(Fault::NotFile);
    }
    file_identity_from_open_file(path, file, &meta).map_err(|_| Fault::Protected)
}

fn check_write(roots: &Roots, path: &Path) -> Result<()> {
    if roots.protected(path) || super::git::is_metadata(path).map_err(|e| Fault::Io("stat", e))? {
        return Err(Fault::Protected);
    }
    Ok(())
}

impl Regular {
    pub fn open(roots: &Roots, path: &Path, write: bool) -> Result<Self> {
        let Some(folder) = path.parent() else {
            return Err(Fault::NotFile);
        };
        if roots.protected(path) {
            return Err(Fault::Protected);
        }
        if write && super::git::git_name(path) {
            return Err(Fault::Protected);
        }
        let parent = Directory::walk(folder, write.then_some(roots))?;
        let named = parent.path.join(path.file_name().ok_or(Fault::NotFile)?);
        if write {
            check_write(roots, &named)?;
        } else if roots.protected(&named) {
            return Err(Fault::Protected);
        }
        let create = match fs::symlink_metadata(&named) {
            Ok(meta) if is_reparse_or_symlink(&meta) => return Err(Fault::Protected),
            Ok(meta) if !meta.is_file() => return Err(Fault::NotFile),
            Ok(_) => false,
            Err(e) if e.kind() == io::ErrorKind::NotFound => write,
            Err(e) => return Err(Fault::Io("stat", e)),
        };
        let file = parent
            .open_child(&named, write, create)
            .map_err(|e| Fault::Io("open", e))?;
        let id = identity(&file, &named)?;
        if !roots.trusted && id.nlink != 1 {
            return Err(Fault::Protected);
        }
        let path = named
            .canonicalize()
            .map_err(|e| Fault::Io("realpath-target", e))?;
        if path.parent() != Some(&parent.path) || roots.protected(&path) {
            return Err(Fault::Protected);
        }
        if write && path != named {
            check_write(roots, &path)?;
        }
        let opened = Self {
            file,
            path,
            id,
            parent,
        };
        opened.verify()?;
        Ok(opened)
    }

    pub fn verify(&self) -> Result<()> {
        self.parent.verify()?;
        let current = self
            .parent
            .open_child(&self.path, false, false)
            .map_err(|e| Fault::Io("open", e))?;
        if identity(&current, &self.path)? != self.id
            || identity(&self.file, &self.path)? != self.id
        {
            return Err(Fault::Protected);
        }
        Ok(())
    }
}
