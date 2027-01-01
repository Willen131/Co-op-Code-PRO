use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as TokioMutex, OwnedMutexGuard};

use crate::error::VcsError;

#[cfg(test)]
mod tests;

pub(crate) const SCRATCH_INDEX_DIR_NAME: &str = "coop-checkpoint-indexes";
pub(crate) const MAX_SCRATCH_INDEX_ENTRIES: usize = 32;
pub(crate) const SCRATCH_INDEX_TTL: Duration = Duration::from_secs(14 * 24 * 60 * 60);
pub(crate) const ORPHAN_LOCK_TTL: Duration = Duration::from_secs(10 * 60);
pub(crate) const WINDOWS_RETRY_MAX_BACKOFFS: usize = 6;

const WINDOWS_RETRY_BACKOFFS_MS: [u64; WINDOWS_RETRY_MAX_BACKOFFS] = [15, 30, 50, 80, 120, 180];
const INDEX_SUFFIX: &str = ".index";
const GIT_LOCK_SUFFIX: &str = ".index.lock";
const SCOPE_LOCK_SUFFIX: &str = ".scope.lock";
const SEED_TMP_MARKER: &str = ".seed.";
const SEED_TMP_SUFFIX: &str = ".tmp";

static SEED_COUNTER: AtomicU64 = AtomicU64::new(1);
static SCOPE_MUTEXES: OnceLock<StdMutex<HashMap<PathBuf, Weak<TokioMutex<()>>>>> = OnceLock::new();

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn scope_index_key(scope_id: &str) -> String {
    hex_lower(&Sha256::digest(scope_id.as_bytes()))
}

fn is_scope_hex_key(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(unix)]
fn has_single_hardlink(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() == 1
}
#[cfg(not(unix))]
fn has_single_hardlink(_meta: &fs::Metadata) -> bool {
    true
}

#[cfg(windows)]
pub(crate) fn is_windows_sharing_or_busy(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5 | 32 | 33))
        || matches!(
            err.kind(),
            ErrorKind::PermissionDenied | ErrorKind::WouldBlock
        )
}
#[cfg(not(windows))]
pub(crate) fn is_windows_sharing_or_busy(_err: &io::Error) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn is_windows_git_lock_contention(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("sharing violation")
        || lower.contains("device or resource busy")
        || lower.contains("resource temporarily unavailable")
        || (lower.contains("unable to create") && lower.contains(".lock"))
}
#[cfg(not(windows))]
pub(crate) fn is_windows_git_lock_contention(_stderr: &str) -> bool {
    false
}

pub(crate) fn windows_retry_backoff(attempt: usize) -> Option<Duration> {
    WINDOWS_RETRY_BACKOFFS_MS
        .get(attempt)
        .copied()
        .map(Duration::from_millis)
}

fn retry_windows_busy_sync<T, F: FnMut() -> io::Result<T>>(mut op: F) -> io::Result<T> {
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if is_windows_sharing_or_busy(&e) => {
                let Some(delay) = windows_retry_backoff(attempt) else {
                    return Err(e);
                };
                attempt += 1;
                std::thread::sleep(delay);
            }
            Err(e) => return Err(e),
        }
    }
}

async fn retry_windows_busy_async<T, F: FnMut() -> io::Result<T>>(mut op: F) -> io::Result<T> {
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if is_windows_sharing_or_busy(&e) => {
                let Some(delay) = windows_retry_backoff(attempt) else {
                    return Err(e);
                };
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
            Err(e) => return Err(e),
        }
    }
}

fn canonical_lock_key(dir: &Path, filename: &str) -> PathBuf {
    let joined = fs::canonicalize(dir)
        .unwrap_or_else(|_| dir.to_path_buf())
        .join(filename);
    #[cfg(windows)]
    {
        PathBuf::from(joined.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        joined
    }
}

fn get_scope_mutex(lock_key: &Path) -> Arc<TokioMutex<()>> {
    let mut map = SCOPE_MUTEXES
        .get_or_init(|| StdMutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(lock_key).and_then(Weak::upgrade) {
        return existing;
    }
    let mutex = Arc::new(TokioMutex::new(()));
    map.insert(lock_key.to_path_buf(), Arc::downgrade(&mutex));
    if map.len() > 64 {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    mutex
}

// Lock the directory inventory only while opening or pruning scope locks.
// Git operations in different scopes never hold this lock.
fn try_lock_file(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if !meta.is_file() || is_symlink_or_reparse(&meta) || !has_single_hardlink(&meta) =>
        {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "unsafe scratch lock",
            ));
        }
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(file)
}

fn catalog(dir: &Path) -> io::Result<File> {
    try_lock_file(&dir.join(".catalog"))
}

async fn acquire_scope(dir: &Path, path: &Path) -> Result<File, VcsError> {
    let acquire = || {
        let _catalog = catalog(dir)?;
        try_lock_file(path)
    };
    let mut attempt = 0;
    loop {
        match acquire() {
            Ok(lock) => return Ok(lock),
            Err(e) if e.kind() == ErrorKind::WouldBlock || is_windows_sharing_or_busy(&e) => {
                let Some(delay) = windows_retry_backoff(attempt) else {
                    return Err(VcsError::io(path, e));
                };
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
            Err(e) => return Err(VcsError::io(path, e)),
        }
    }
}

pub(crate) struct ScratchIndexLease {
    _in_proc_guard: OwnedMutexGuard<()>,
    lock_file: Option<File>,
    lock_path: PathBuf,
    index_path: PathBuf,
    scratch_dir: PathBuf,
    was_seeded: bool,
}

impl ScratchIndexLease {
    pub(crate) fn index_path(&self) -> &Path {
        &self.index_path
    }
    pub(crate) fn was_seeded(&self) -> bool {
        self.was_seeded
    }

    pub(crate) fn touch_and_prune(&self) {
        let _ = record_index_use(&self.index_path);
        let _ = prune_scratch_indexes(&self.scratch_dir);
    }
}

impl Drop for ScratchIndexLease {
    fn drop(&mut self) {
        if let Ok(_catalog) = catalog(&self.scratch_dir) {
            drop(self.lock_file.take());
            let _ = remove_file_if_regular(&self.lock_path);
        }
    }
}

pub(crate) async fn acquire_scratch_index(
    git_dir: &Path,
    common_dir: &Path,
    scope_id: &str,
) -> Result<ScratchIndexLease, VcsError> {
    let scratch_dir = ensure_safe_scratch_dir(common_dir)?;
    let scope_key = scope_index_key(scope_id);
    let lock_name = format!("{scope_key}{SCOPE_LOCK_SUFFIX}");
    let index_path = scratch_dir.join(format!("{scope_key}{INDEX_SUFFIX}"));
    let lock_path = scratch_dir.join(&lock_name);
    let git_lock_path = scratch_dir.join(format!("{scope_key}{GIT_LOCK_SUFFIX}"));
    let lock_key = canonical_lock_key(&scratch_dir, &lock_name);

    let in_proc_guard = get_scope_mutex(&lock_key).lock_owned().await;
    let lock_file = acquire_scope(&scratch_dir, &lock_path).await?;
    let mut lease = ScratchIndexLease {
        _in_proc_guard: in_proc_guard,
        lock_file: Some(lock_file),
        lock_path,
        index_path: index_path.clone(),
        scratch_dir: scratch_dir.clone(),
        was_seeded: false,
    };

    if validate_safe_regular_file(&git_lock_path)?.is_some() {
        let meta =
            fs::symlink_metadata(&git_lock_path).map_err(|e| VcsError::io(&git_lock_path, e))?;
        if !is_older_than(&meta, SystemTime::now(), ORPHAN_LOCK_TTL) {
            return Err(invalid_path(&git_lock_path, "scratch Git index is busy"));
        }
        retry_windows_busy_async(|| remove_file_if_regular(&git_lock_path))
            .await
            .map_err(|e| VcsError::io(&git_lock_path, e))?;
    }

    let need_seed = match validate_safe_regular_file(&index_path)? {
        Some(0) => {
            retry_windows_busy_async(|| remove_file_if_regular(&index_path))
                .await
                .map_err(|e| VcsError::io(&index_path, e))?;
            true
        }
        Some(_) => false,
        None => true,
    };
    if need_seed {
        seed_from_real_index(
            &git_dir.join("index"),
            &scratch_dir,
            &scope_key,
            &index_path,
        )
        .await?;
        lease.was_seeded = true;
    }
    Ok(lease)
}

pub(crate) fn remove_scratch_index_file(index_path: &Path) -> io::Result<()> {
    retry_windows_busy_sync(|| remove_file_if_regular(index_path))
}

fn invalid_path(path: &Path, reason: &str) -> VcsError {
    VcsError::InvalidPath {
        path: path.display().to_string(),
        reason: reason.to_string(),
    }
}

fn verify_real_dir(dir: &Path) -> Result<(), VcsError> {
    let meta = fs::symlink_metadata(dir).map_err(|e| VcsError::io(dir, e))?;
    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(invalid_path(
            dir,
            "scratch index directory must be a real directory",
        ));
    }
    Ok(())
}

fn ensure_safe_scratch_dir(common_dir: &Path) -> Result<PathBuf, VcsError> {
    if !fs::metadata(common_dir)
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Err(invalid_path(
            common_dir,
            "git common dir is missing or not a directory",
        ));
    }
    let dir = common_dir.join(SCRATCH_INDEX_DIR_NAME);
    if let Err(e) = fs::create_dir(&dir) {
        if e.kind() != ErrorKind::AlreadyExists {
            return Err(VcsError::io(&dir, e));
        }
        verify_real_dir(&dir)?;
        return Ok(dir);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

fn validate_safe_regular_file(path: &Path) -> Result<Option<u64>, VcsError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Ok(m) if !is_symlink_or_reparse(&m) && m.is_file() && has_single_hardlink(&m) => {
            Ok(Some(m.len()))
        }
        Ok(_) => Err(invalid_path(
            path,
            "unsafe scratch index entry (symlink, dir, or hardlink)",
        )),
        Err(e) => Err(VcsError::io(path, e)),
    }
}

fn create_exclusive_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

async fn seed_from_real_index(
    real_index: &Path,
    scratch_dir: &Path,
    scope_key: &str,
    index_path: &Path,
) -> Result<(), VcsError> {
    match fs::symlink_metadata(real_index) {
        Ok(m) if !is_symlink_or_reparse(&m) && m.is_file() && m.len() > 0 => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(VcsError::io(real_index, e)),
    }
    let seq = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = scratch_dir.join(format!(
        "{scope_key}{SEED_TMP_MARKER}{}-{seq}{SEED_TMP_SUFFIX}",
        std::process::id()
    ));
    let mut src = retry_windows_busy_async(|| File::open(real_index))
        .await
        .map_err(|e| VcsError::io(real_index, e))?;
    let mut dst = create_exclusive_file(&tmp).map_err(|e| VcsError::io(&tmp, e))?;
    let copy_res = io::copy(&mut src, &mut dst).and_then(|_| dst.flush());
    drop((dst, src));
    if let Err(e) = copy_res {
        let _ = remove_file_if_regular(&tmp);
        return Err(VcsError::io(&tmp, e));
    }
    if let Err(e) = retry_windows_busy_async(|| fs::rename(&tmp, index_path)).await {
        let _ = remove_file_if_regular(&tmp);
        return Err(VcsError::io(index_path, e));
    }
    Ok(())
}

fn record_index_use(index_path: &Path) -> io::Result<()> {
    retry_windows_busy_sync(|| {
        let meta = fs::symlink_metadata(index_path)?;
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "non-regular scratch index",
            ));
        }
        // Git relies on index mtime to detect racily clean entries.
        let times = fs::FileTimes::new().set_accessed(SystemTime::now());
        OpenOptions::new()
            .write(true)
            .open(index_path)?
            .set_times(times)
    })
}

fn remove_file_if_regular(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Ok(meta) if is_symlink_or_reparse(&meta) || !meta.is_file() => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "refusing to delete symlink or non-file",
        )),
        Ok(_) => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    }
}

fn is_older_than(meta: &fs::Metadata, now: SystemTime, threshold: Duration) -> bool {
    meta.modified()
        .ok()
        .and_then(|m| now.duration_since(m).ok())
        .is_some_and(|age| age >= threshold)
}

pub(crate) fn prune_scratch_indexes(dir: &Path) -> Result<(), VcsError> {
    prune_scratch_indexes_at(
        dir,
        SystemTime::now(),
        MAX_SCRATCH_INDEX_ENTRIES,
        SCRATCH_INDEX_TTL,
        ORPHAN_LOCK_TTL,
    )
}

pub(crate) fn prune_scratch_indexes_at(
    dir: &Path,
    now: SystemTime,
    max_entries: usize,
    ttl: Duration,
    orphan_lock_ttl: Duration,
) -> Result<(), VcsError> {
    verify_real_dir(dir)?;
    let _catalog = catalog(dir).map_err(|e| VcsError::io(dir, e))?;
    let (mut locks, mut indexes) = (Vec::new(), Vec::new());

    for entry_res in fs::read_dir(dir).map_err(|e| VcsError::io(dir, e))? {
        let Ok(entry) = entry_res else { continue };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if let Some(k) = name
            .strip_suffix(SCOPE_LOCK_SUFFIX)
            .filter(|k| is_scope_hex_key(k))
        {
            locks.push((false, k.to_string(), path, meta));
        } else if let Some(k) = name
            .strip_suffix(GIT_LOCK_SUFFIX)
            .filter(|k| is_scope_hex_key(k))
        {
            locks.push((true, k.to_string(), path, meta));
        } else if let Some(k) = name
            .strip_suffix(INDEX_SUFFIX)
            .filter(|k| is_scope_hex_key(k))
        {
            let used = meta
                .accessed()
                .unwrap_or(UNIX_EPOCH)
                .max(meta.modified().unwrap_or(UNIX_EPOCH));
            indexes.push((k.to_string(), path, used));
        } else if name.ends_with(SEED_TMP_SUFFIX)
            && let Some((k, _)) = name.split_once(SEED_TMP_MARKER)
            && is_scope_hex_key(k)
        {
            locks.push((true, k.to_string(), path, meta));
        }
    }

    // Process scope locks before git locks so active scope locks protect their git lock.
    locks.sort_by_key(|(is_git, _, _, _)| *is_git);
    let mut active_scopes = HashSet::new();
    for (is_git, key, path, meta) in locks {
        if is_git && active_scopes.contains(&key) {
            continue;
        }
        let reclaimed = if is_git {
            is_older_than(&meta, now, orphan_lock_ttl) && remove_file_if_regular(&path).is_ok()
        } else if let Ok(unused) = try_lock_file(&path) {
            drop(unused);
            remove_file_if_regular(&path).is_ok()
        } else {
            false
        };
        if !reclaimed {
            active_scopes.insert(key);
        }
    }

    let mut live_indexes = Vec::with_capacity(indexes.len());
    for (key, path, mtime) in indexes {
        let expired = now.duration_since(mtime).ok().is_some_and(|age| age > ttl);
        if expired && !active_scopes.contains(&key) && remove_file_if_regular(&path).is_ok() {
            continue;
        }
        live_indexes.push((key, path, mtime));
    }

    if live_indexes.len() > max_entries {
        live_indexes.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
        let mut remaining = live_indexes.len();
        for (key, path, _) in live_indexes {
            if remaining <= max_entries {
                break;
            }
            if !active_scopes.contains(&key) && remove_file_if_regular(&path).is_ok() {
                remaining -= 1;
            }
        }
    }
    Ok(())
}
