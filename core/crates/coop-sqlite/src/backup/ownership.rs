//! Hold exclusive database ownership across migration and normal operation.
//! Release the OS lock before an immediate reopen, including after a fork.
use crate::SqliteError;
use std::{
    fs::{self, File},
    path::Path,
};

pub(crate) struct DatabaseOwnership(File);

impl Drop for DatabaseOwnership {
    fn drop(&mut self) {
        // On Unix a concurrent fork can hold the open file description until exec.
        // Explicitly release the lock so an immediate reopen does not depend on that child.
        let _ = self.0.unlock();
    }
}

#[cfg(all(test, unix))]
#[test]
fn ownership_ends_even_if_a_fork_inherited_the_file() -> Result<(), SqliteError> {
    let dir = super::Staging::new(&std::env::temp_dir().join("ownership"))?;
    let path = &dir.0;
    let guard = acquire(path)?;
    let inherited = guard.0.try_clone()?;
    assert!(matches!(
        acquire(path),
        Err(SqliteError::ServerOwnsDatabase { .. })
    ));
    drop(guard);
    let reopened = acquire(path)?;
    drop(inherited);
    drop(reopened);
    fs::remove_file(path.with_extension("sqlite.rust.lock"))?;
    Ok(())
}

pub(crate) fn acquire(path: &Path) -> Result<DatabaseOwnership, SqliteError> {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".rust.lock");
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)?;
    match file.try_lock() {
        Ok(()) => Ok(DatabaseOwnership(file)),
        Err(fs::TryLockError::WouldBlock) => {
            Err(SqliteError::ServerOwnsDatabase { owner_pid: None })
        }
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}
