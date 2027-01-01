//! Locate the matching cookie store and Local State for a legacy partition.
//! Reject linked assets and keep SQLite scratch files in a private directory.

use super::OsCryptError;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn profile_file(path: &Path) -> Result<bool, OsCryptError> {
    coop_sqlite::home_resolution::profile_file_exists(path)
        .map_err(|source| OsCryptError::Io { op: "inspect legacy profile", source })
}

pub(super) fn partition_source(
    home: &Path,
    name: &str,
) -> Result<Option<(PathBuf, PathBuf)>, OsCryptError> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\\', '\0', ':']) {
        return Err(OsCryptError::InvalidPartition(name.to_owned()));
    }
    for base in ["userdata/desktop-userdata", "desktop-userdata"] {
        let profile = home.join(base);
        let network = profile.join("Partitions").join(name).join("Network");
        if profile_file(&network.join("Cookies"))? {
            return Ok(Some((network, profile.join("Local State"))));
        }
    }
    Ok(None)
}

pub(super) struct TempDirGuard(PathBuf);

impl TempDirGuard {
    pub(super) fn create(prefix: &str) -> Result<Self, OsCryptError> {
        let dir = std::env::temp_dir().join(format!("{prefix}-{:032x}", rand::random::<u128>()));
        fs::create_dir(&dir)
            .map_err(|source| OsCryptError::Io { op: "create temp dir", source })?;
        Ok(Self(dir))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
