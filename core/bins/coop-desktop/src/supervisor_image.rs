//! Windows server images are content-addressed, pinned against replacement while
//! launching and never executed from the installation directory.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::AsRawHandle,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
};

use super::super::{SupervisorConfig, SupervisorError, generate_random_hex, io_err};
use crate::boot_paths::normalize_home_hash;

// Only directory names are abbreviated. Identity checks always use all 64 digits.
const SHORT: usize = 24;
const LEGACY: usize = 64;
const EXE: &str = "coop-server.exe";

pub(crate) struct Image {
    pub path: PathBuf,
    pub digest: String,
    pub id: [u32; 3],
    _pinned: File,
}

fn root() -> io::Result<PathBuf> {
    std::env::var_os("COOP_SERVER_HOST_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("coop-code/server-host"))
        })
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("absolute server host root required"))
}

fn pin(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
}

// Dropping Image::prepare cannot abort a running spawn_blocking job. Check
// its lifetime at each read so a dropped generation also retires its own
// temporary file before the desktop runtime finishes shutting down.
struct StagingReader<'a> {
    file: &'a mut File,
    cancelled: &'a dyn Fn() -> bool,
}

impl Read for StagingReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        ensure_active(self.cancelled)?;
        self.file.read(buf)
    }
}

fn ensure_active(cancelled: &dyn Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        // io::copy retries Interrupted. Return a terminal error for cancellation.
        return Err(io::Error::other("server relocation cancelled"));
    }
    Ok(())
}

fn hash(file: &mut impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn file_id(file: &File) -> io::Result<[u32; 3]> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed handle is live and info is writable for this call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok([
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ])
}

fn destination(root: &Path, home: &Path, digest: &str, width: usize) -> io::Result<PathBuf> {
    if digest.len() != LEGACY || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other("invalid server digest"));
    }
    let path = root
        .join(&normalize_home_hash(home)[..width])
        .join(&digest[..width])
        .join(EXE);
    if path.as_os_str().encode_wide().count() >= 240 {
        return Err(io::Error::other(
            "relocated server path must be shorter than 240 UTF-16 units",
        ));
    }
    Ok(path)
}

impl Image {
    pub(crate) async fn prepare(config: &SupervisorConfig) -> Result<Self, SupervisorError> {
        let source = config.server_binary.clone();
        let home = config.state_dir.clone();
        let attempt = std::sync::Arc::new(());
        let active = std::sync::Arc::downgrade(&attempt);
        let job = tokio::task::spawn_blocking(move || {
            let cancelled = || active.strong_count() == 0;
            let root = root()?;
            let mut retries = [20, 60, 180, 400].into_iter();
            loop {
                match Self::stage_while_active(&root, &home, &source, &cancelled) {
                    Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33 | 1224)) => {
                        let Some(ms) = retries.next() else {
                            return Err(e);
                        };
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                    result => return result,
                }
            }
        });
        job.await
            .map_err(|e| io_err("join server relocation", io::Error::other(e)))?
            .map_err(|e| io_err("relocate server", e))
    }

    #[cfg(test)]
    pub(super) fn stage(root: &Path, home: &Path, source: &Path) -> io::Result<Self> {
        Self::stage_while_active(root, home, source, &|| false)
    }

    pub(super) fn stage_while_active(
        root: &Path,
        home: &Path,
        source: &Path,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Self> {
        ensure_active(cancelled)?;
        let mut source = pin(source)?;
        let mut original = StagingReader {
            file: &mut source,
            cancelled,
        };
        let digest = hash(&mut original)?;
        let path = destination(root, home, &digest, SHORT)?;
        if let Ok(image) = Self::verify_while_active(path.clone(), &digest, cancelled) {
            return Ok(image);
        }
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("missing cache directory"))?;
        ensure_active(cancelled)?;
        fs::create_dir_all(dir)?;
        let tmp = path.with_file_name(format!("{}.tmp", generate_random_hex(5)));
        let mut out = File::create_new(&tmp)?;
        let copy = (|| {
            original.file.rewind()?;
            io::copy(&mut original, &mut out)?;
            out.flush()?;
            out.sync_all()?;
            drop(out);
            let actual = hash(&mut StagingReader {
                file: &mut pin(&tmp)?,
                cancelled,
            })?;
            if actual != digest {
                return Err(io::Error::other("relocated server copy checksum mismatch"));
            }
            ensure_active(cancelled)?;
            fs::rename(&tmp, &path)
        })();
        if let Err(e) = copy {
            let _ = fs::remove_file(tmp);
            // A competing launcher may have published the same verified image.
            ensure_active(cancelled)?;
            return Self::verify_while_active(path, &digest, cancelled).map_err(|_| e);
        }
        Self::verify_while_active(path, &digest, cancelled)
    }

    pub(super) fn previous(&self, home: &Path, digest: &str) -> io::Result<Self> {
        if digest == self.digest {
            return Ok(Self {
                path: self.path.clone(),
                digest: self.digest.clone(),
                id: self.id,
                _pinned: self._pinned.try_clone()?,
            });
        }
        Self::verify(
            destination(self.cache_root()?, home, digest, SHORT)?,
            digest,
        )
    }

    fn cache_root(&self) -> io::Result<&Path> {
        self.path
            .ancestors()
            .nth(3)
            .ok_or_else(|| io::Error::other("missing server cache root"))
    }

    pub(super) fn legacy(&self, home: &Path, digest: &str) -> io::Result<Self> {
        Self::verify(
            destination(self.cache_root()?, home, digest, LEGACY)?,
            digest,
        )
    }

    pub(super) fn collect_history(&self, home: &Path) {
        let Ok(root) = self.cache_root() else { return };
        let root = root.to_owned();
        let home = home.to_owned();
        let active = self.id;
        tokio::task::spawn_blocking(move || collect_history(&root, &home, active));
    }

    fn verify(path: PathBuf, digest: &str) -> io::Result<Self> {
        Self::verify_while_active(path, digest, &|| false)
    }

    fn verify_while_active(
        path: PathBuf,
        digest: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<Self> {
        let mut file = pin(&path)?;
        if hash(&mut StagingReader {
            file: &mut file,
            cancelled,
        })? != digest
        {
            return Err(io::Error::other("server cache checksum mismatch"));
        }
        Ok(Self {
            path,
            digest: digest.into(),
            id: file_id(&file)?,
            _pinned: file,
        })
    }
}

// Keep each parent open without delete sharing so a junction cannot be
// substituted between directory enumeration and opening the child.
fn directory(path: &Path, access: u32) -> io::Result<File> {
    let dir = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("unexpected server cache directory"));
    }
    Ok(dir)
}

fn delete_verified(file: File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: file owns the live DELETE-capable handle until this call returns.
    // The information class, initialized structure and buffer size match.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn collect_slot(path: &Path, prefix: &str, active: [u32; 3]) -> io::Result<()> {
    let dir = directory(path, DELETE)?;
    let mut entries = fs::read_dir(path)?;
    if !entries
        .next()
        .transpose()?
        .is_some_and(|item| item.file_name() == EXE)
        || entries.next().is_some()
    {
        return Ok(());
    }
    drop(entries);
    // Concurrent launches pin the executable without delete sharing. A busy
    // image simply remains for the next successful lease acquisition.
    let mut file = OpenOptions::new()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path.join(EXE))?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || file_id(&file)? == active
        || !hash(&mut file)?.starts_with(prefix)
    {
        return Ok(());
    }
    delete_verified(file)?;
    delete_verified(dir)
}

pub(super) fn collect_history(root: &Path, home: &Path, active: [u32; 3]) {
    let Ok(_root) = directory(root, 0) else {
        return;
    };
    let namespace = normalize_home_hash(home);
    for width in [SHORT, LEGACY] {
        let parent = root.join(&namespace[..width]);
        let Ok(_parent) = directory(&parent, 0) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(prefix) = name.to_str()
                && prefix.len() == width
                && prefix.bytes().all(|b| b.is_ascii_hexdigit())
                && let Err(error) = collect_slot(&entry.path(), prefix, active)
            {
                tracing::debug!(%error, "Skipped cached server image");
            }
        }
    }
}
