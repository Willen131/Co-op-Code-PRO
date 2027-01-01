//! Publish verified snapshot files and remove private interrupted staging directories.
//! Only the exclusive database owner cleans matching stages. Never recurse into unknown data.
use super::{BackupSnapshot, SqliteError, backup_path, manifest};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

pub(super) struct Staging(pub(super) PathBuf);

impl Staging {
    pub(super) fn new(destination: &Path) -> Result<Self, SqliteError> {
        for index in 0.. {
            let mut name = destination.as_os_str().to_owned();
            name.push(format!(".stage-{}-{index}", std::process::id()));
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&name) {
                Ok(()) => return Ok(Self(PathBuf::from(name).join("snapshot.sqlite"))),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(SqliteError::Busy)
    }

    pub(super) fn publish(&self, destination: &Path) -> Result<(), std::io::Error> {
        File::options().write(true).open(&self.0)?.sync_all()?;
        // A link installs the staged inode atomically without rename's replace-on-Unix race.
        fs::hard_link(&self.0, destination)?;
        sync_parent(destination)
    }

    pub(super) fn replace(&self, destination: &Path) -> io::Result<()> {
        File::options().write(true).open(&self.0)?.sync_all()?;
        fs::rename(&self.0, destination)?;
        sync_parent(destination)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = remove_stage(dir);
        }
    }
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn sync_parent(_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(parent_dir(_path))?.sync_all()?;
    Ok(())
}

pub(super) fn manifest_path(destination: &Path) -> PathBuf {
    let mut path = destination.as_os_str().to_owned();
    path.push(".manifest.json");
    path.into()
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn remove_stage(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || is_link(&meta) {
        return Ok(());
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !matches!(
            entry.file_name().to_str(),
            Some(
                "snapshot.sqlite"
                    | "snapshot.sqlite-wal"
                    | "snapshot.sqlite-shm"
                    | "snapshot.sqlite-journal"
            )
        ) {
            return Ok(());
        }
        let file = entry.path();
        let meta = fs::symlink_metadata(&file)?;
        if !meta.is_file() || is_link(&meta) {
            return Ok(());
        }
        files.push(file);
    }
    for file in files {
        fs::remove_file(file)?;
    }
    fs::remove_dir(dir)
}

fn matches_stage(name: &str, base: &str) -> bool {
    let Some((pid, index)) = name
        .strip_prefix(base)
        .and_then(|s| s.strip_prefix(".stage-"))
        .and_then(|s| s.split_once('-'))
    else {
        return false;
    };
    [pid, index]
        .iter()
        .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
}

pub(crate) fn cleanup_interrupted(db: &Path) -> io::Result<()> {
    let Some(name) = db.file_name().and_then(|s| s.to_str()) else {
        return Ok(());
    };
    let destination = backup_path(Path::new(name));
    let sidecar = manifest_path(&destination);
    let patterns = [Some(name), destination.to_str(), sidecar.to_str()];
    // A locked orphan (e.g. in a scanner) must not prevent reclamation of
    // other snapshots. Retain only one failure for the startup diagnostic.
    let mut first_error = None;
    for entry in fs::read_dir(parent_dir(db))? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        if let Some(file) = entry.file_name().to_str()
            && patterns
                .iter()
                .flatten()
                .any(|base| matches_stage(file, base))
            && let Err(error) = remove_stage(&entry.path())
        {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

// The baseline bounds the migration count. Cap untrusted string fields too.
pub(super) const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

pub(super) fn read_manifest(path: &Path) -> Result<Option<Vec<u8>>, SqliteError> {
    use std::io::Read;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if !meta.is_file() || is_link(&meta) {
        return Err(SqliteError::BackupIntegrityFailed {
            reason: "expected regular manifest file".into(),
        });
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    check_manifest_size(&bytes)?;
    Ok(Some(bytes))
}

pub(super) fn check_manifest_size(bytes: &[u8]) -> Result<(), SqliteError> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(SqliteError::BackupIntegrityFailed {
            reason: "oversized backup manifest".into(),
        });
    }
    Ok(())
}

pub(super) fn write_manifest(
    path: &Path,
    snapshot: &BackupSnapshot,
    zero_copy: bool,
) -> Result<(), SqliteError> {
    let bytes = manifest(snapshot, zero_copy);
    check_manifest_size(&bytes)?;
    super::check_space(path, bytes.len() as u64)?;
    let staging = Staging::new(path)?;
    fs::write(&staging.0, bytes)?;
    if path.try_exists()? {
        staging.replace(path)?;
    } else {
        staging.publish(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_limit_is_symmetric_and_preserves_published_receipt() -> Result<(), SqliteError> {
        let stage = Staging::new(&std::env::temp_dir().join("coop-sqlite-manifest-limit"))?;
        for zero_copy in [true, false] {
            let mut snapshot = BackupSnapshot {
                source_identity: String::new(),
                ledger: Vec::new(),
                sequences: Default::default(),
            };
            let overhead = manifest(&snapshot, zero_copy).len();
            snapshot.source_identity = "a".repeat(MAX_MANIFEST_BYTES as usize - overhead);
            let expected = manifest(&snapshot, zero_copy);
            assert_eq!(expected.len() as u64, MAX_MANIFEST_BYTES);
            write_manifest(&stage.0, &snapshot, zero_copy)?;
            assert_eq!(read_manifest(&stage.0)?.as_ref(), Some(&expected));
            snapshot.source_identity.push('b');
            assert!(matches!(
                write_manifest(&stage.0, &snapshot, zero_copy),
                Err(SqliteError::BackupIntegrityFailed { .. })
            ));
            assert_eq!(fs::read(&stage.0)?, expected);
            fs::write(&stage.0, manifest(&snapshot, zero_copy))?;
            assert!(matches!(
                read_manifest(&stage.0),
                Err(SqliteError::BackupIntegrityFailed { .. })
            ));
        }
        Ok(())
    }
}
