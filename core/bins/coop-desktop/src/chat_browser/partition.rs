//! Only the dedicated Electron WebChat partition may be cleared offline.
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const STORAGE: &[&str] = &[
    "Cookies",
    "Cookies-journal",
    "Cookies-wal",
    "Cookies-shm",
    "Network/Cookies",
    "Network/Cookies-journal",
    "Network/Cookies-wal",
    "Network/Cookies-shm",
    "Local Storage",
    "Session Storage",
    "IndexedDB",
    "Service Worker",
    "WebStorage",
    "File System",
    "databases",
    "SharedStorage",
    "SharedStorage-wal",
    "SharedStorage-shm",
    "SharedStorage-journal",
    "Shared Dictionary",
    "Trust Tokens",
    "Trust Tokens-journal",
    "DIPS",
    "DIPS-wal",
    "DIPS-shm",
    "QuotaManager",
    "QuotaManager-journal",
    "ShaderCache",
    "GPUCache",
];

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(m) => {
            #[cfg(windows)]
            let link = {
                use std::os::windows::fs::MetadataExt;
                m.file_attributes() & 0x400 != 0
            };
            #[cfg(not(windows))]
            let link = m.is_symlink();
            if link || !(m.is_file() || m.is_dir()) {
                return Err(io::Error::other("Unsafe WebChat storage entry."));
            }
            Ok(Some(m))
        }
    }
}

fn validate_tree(path: &Path, depth: usize) -> io::Result<()> {
    if depth > 128 {
        return Err(io::Error::other("WebChat storage nesting limit reached."));
    }
    let m = metadata(path)?.ok_or_else(|| io::Error::other("WebChat storage changed."))?;
    if m.is_dir() {
        for item in fs::read_dir(path)? {
            validate_tree(&item?.path(), depth + 1)?;
        }
    }
    Ok(())
}

fn clear(home: &Path) -> io::Result<()> {
    let absent = || io::Error::other("No isolated WebChat partition is available.");
    if !home.is_absolute()
        || home.parent().is_none()
        || !metadata(home)?.is_some_and(|m| m.is_dir())
    {
        return Err(absent());
    }
    let home = home.canonicalize()?;
    let profile = home.join("desktop-userdata");
    let partitions = profile.join("Partitions");
    let chat = partitions.join("coop-chat-browser");
    for dir in [&profile, &partitions, &chat] {
        if !metadata(dir)?.is_some_and(|m| m.is_dir()) || dir.canonicalize()? != *dir {
            return Err(absent());
        }
    }
    for dir in [&profile, &chat] {
        for lock in ["SingletonLock", "SingletonSocket", "lockfile"] {
            if metadata(&dir.join(lock))?.is_some() {
                return Err(io::Error::other(
                    "Close the WebChat browser before clearing site data.",
                ));
            }
        }
    }
    if metadata(&chat.join("Network"))?.is_some_and(|m| !m.is_dir()) {
        return Err(absent());
    }
    let mut targets = Vec::new();
    for relative in STORAGE {
        let path = chat.join(relative);
        if metadata(&path)?.is_none() {
            continue;
        }
        validate_tree(&path, 0)?;
        targets.push(path);
    }
    if targets.is_empty() {
        return Ok(());
    }
    let staging = chat.join(format!(".clear-{:032x}", rand::random::<u128>()));
    fs::create_dir(&staging)?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (index, path) in targets.into_iter().enumerate() {
        let new = staging.join(index.to_string());
        if let Err(err) = fs::rename(&path, &new) {
            for (old, temp) in moved.into_iter().rev() {
                fs::rename(temp, old)?;
            }
            fs::remove_dir(&staging)?;
            return Err(err);
        }
        moved.push((path, new));
    }
    if staging.canonicalize()?.parent() != Some(chat.as_path()) {
        return Err(absent());
    }
    validate_tree(&staging, 0)?;
    fs::remove_dir_all(staging)
}

pub(in crate::host_port) fn dispatch(
    home: Option<&Path>,
    payload: &Value,
) -> Result<Value, String> {
    if !payload.is_null() {
        return Err("Clearing WebChat site data takes no parameters.".into());
    }
    let home = home.ok_or("Desktop profile is unavailable.")?;
    clear(home).map_err(|e| e.to_string())?;
    Ok(Value::Null)
}
