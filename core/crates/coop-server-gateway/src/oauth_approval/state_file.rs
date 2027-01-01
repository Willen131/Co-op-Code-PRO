//! Private no-follow file I/O for approval failure counters.
use super::{Buckets, PairingState};
use crate::auth::random_hex;
use crate::mobile_files_fs::{
    is_reparse_or_symlink, open_regular_nofollow, verify_post_read_toctou,
};
use coop_process_guard::create_private_file;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

const MAX_BYTES: u64 = 1024 * 1024;

fn check_directory(path: &Path, create: bool) -> io::Result<()> {
    let mut dirs: Vec<_> = path.ancestors().skip(1).filter(|p| p.has_root()).collect();
    while let Some(dir) = dirs.pop() {
        if create && let Err(e) = fs::symlink_metadata(dir) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
            let builder = &mut fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(dir)
                && e.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(e);
            }
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(())
}

// The lock must survive replacement of the data inode. Re-read under it for sibling services.
pub(super) fn lock_state(path: &Path, create: bool) -> io::Result<File> {
    check_directory(path, create)?;
    let lock = path.with_added_extension("lock");
    if create
        && let Err(e) = create_private_file(&lock)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let (file, before) = open_regular_nofollow(&lock).map_err(io::Error::other)?;
    file.lock()?;
    let (_, current) = open_regular_nofollow(&lock).map_err(io::Error::other)?;
    if !before.same_file(&current) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum StoredState {
    Split(PairingState),
    Shared(Buckets),
}

pub(super) fn load(path: &Path, now: i64) -> io::Result<PairingState> {
    let (mut file, id) = open_regular_nofollow(path).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let parent = path
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    let canonical = parent.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    verify_post_read_toctou(&parent, &canonical, &file, &id).map_err(io::Error::other)?;
    let mut state = match serde_json::from_slice(&bytes)? {
        StoredState::Split(state) => state,
        // The old file could contain IDs from both groups. Reconciliation under
        // the file lock retains the full count and deadline for each overlap.
        StoredState::Shared(shared) => PairingState {
            ordinary: shared.clone(),
            gemini: shared,
        },
    };
    for buckets in [&mut state.ordinary, &mut state.gemini] {
        buckets.local.prune(now)?;
        buckets.funnel.prune(now)?;
    }
    Ok(state)
}

pub(super) fn save(path: &Path, state: &PairingState) -> io::Result<()> {
    // Keep the original wire format for installations using ordinary pairing alone.
    let bytes = if state.gemini.is_empty() {
        serde_json::to_vec(&state.ordinary)?
    } else {
        serde_json::to_vec(state)?
    };
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    check_directory(path, false)?;
    let temp = path.with_added_extension(format!("{}.tmp", random_hex(16)));
    let mut file = create_private_file(&temp)?;
    let result = (|| {
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        check_directory(path, false)?;
        open_regular_nofollow(&temp).map_err(io::Error::other)?;
        match fs::symlink_metadata(path) {
            Ok(_) => drop(open_regular_nofollow(path).map_err(io::Error::other)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    #[cfg(unix)]
    File::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
    Ok(())
}
