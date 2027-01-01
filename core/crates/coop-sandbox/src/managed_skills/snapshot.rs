//! Build a bounded projection of skill packages. Provider state next to
//! packages is never copied. Never open an existing destination for writing.
use super::{invalid, is_symlink_or_reparse_point, lstat_optional};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 16_384;
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DEPTH: usize = 24;

struct Scan {
    remaining: usize,
    bytes: u64,
    files: BTreeSet<PathBuf>,
}

fn private(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let stem = name.split('.').find(|s| !s.is_empty());
    matches!(
        stem,
        Some(
            "auth"
                | "credentials"
                | "secrets"
                | "tokens"
                | "oauth_creds"
                | "config"
                | "settings"
                | "sessions"
                | "archived_sessions"
                | "mcp"
                | "mcp_servers"
                | "hooks"
                | "rules"
                | "env"
                | "git"
                | "gemini"
                | "history"
                | "oauth"
                | "session"
                | "token"
                | "auth-profiles"
        )
    ) || name.ends_with(".sqlite")
        || name.ends_with(".db")
}

impl Scan {
    fn collect(&mut self, dir: &Path, relative: &Path, package: bool) -> io::Result<()> {
        if relative.components().count() > MAX_DEPTH {
            return Err(invalid());
        }
        let package = package
            || lstat_optional(&dir.join("SKILL.md"))?
                .is_some_and(|m| m.is_file() && !is_symlink_or_reparse_point(&m));
        for entry in fs::read_dir(dir)? {
            self.remaining = self.remaining.checked_sub(1).ok_or_else(invalid)?;
            let entry = entry?;
            let name = entry.file_name();
            if private(&name.to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_symlink_or_reparse_point(&meta) {
                continue;
            }
            let child = relative.join(name);
            if meta.is_dir() {
                self.collect(&path, &child, package)?;
            } else if package && meta.is_file() {
                self.bytes = self.bytes.checked_sub(meta.len()).ok_or_else(invalid)?;
                self.files.insert(child);
            }
        }
        Ok(())
    }
}

pub(super) fn plain_file(path: &Path) -> io::Result<File> {
    if !super::directory(path.parent().ok_or_else(invalid)?, false)? {
        return Err(invalid());
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || is_symlink_or_reparse_point(&meta) {
        return Err(invalid());
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || is_symlink_or_reparse_point(&opened) || !single_link(&file)? {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
            return Err(invalid());
        }
    }
    Ok(file)
}

#[cfg(unix)]
fn single_link(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink() == 1)
}

#[cfg(windows)]
fn single_link(file: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct FileStandardInfo {
        allocation_size: i64,
        end_of_file: i64,
        number_of_links: u32,
        delete_pending: u8,
        directory: u8,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut std::ffi::c_void,
            class: i32,
            info: *mut FileStandardInfo,
            size: u32,
        ) -> i32;
    }
    let mut info = FileStandardInfo::default();
    // SAFETY: FileStandardInfo (class 1) receives a live buffer for this open file.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            1,
            &mut info,
            size_of::<FileStandardInfo>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.number_of_links == 1)
}

fn copy_files(source: &Path, stage: &Path, files: BTreeSet<PathBuf>) -> io::Result<()> {
    let mut remaining = MAX_BYTES;
    for relative in files {
        let path = source.join(&relative);
        let dest = stage.join(relative);
        let input = plain_file(&path)?;
        super::directory(dest.parent().ok_or_else(invalid)?, true)?;
        let mut output = File::create_new(dest)?;
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            input.metadata()?.permissions().mode() & 0o111 != 0
        };
        let size = io::copy(&mut input.take(remaining + 1), &mut output)?;
        remaining = remaining.checked_sub(size).ok_or_else(invalid)?;
        output.flush()?;
        let mut perms = output.metadata()?.permissions();
        perms.set_readonly(true);
        #[cfg(unix)]
        if executable {
            use std::os::unix::fs::PermissionsExt;
            perms.set_mode(perms.mode() | 0o100);
        }
        output.set_permissions(perms)?;
    }
    Ok(())
}

// Preserve a live snapshot across turns when neither side changed. A writable
// copy or an extra file is stale even if the source timestamps still match.
fn current(source: &Path, target: &Path, files: &BTreeSet<PathBuf>) -> io::Result<bool> {
    if !super::directory(target, false)? {
        return Ok(false);
    }
    let mut pending = vec![PathBuf::new()];
    let mut remaining = MAX_ENTRIES;
    let mut bytes = MAX_BYTES;
    let mut found = 0;
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(target.join(&relative))? {
            remaining = remaining.checked_sub(1).ok_or_else(invalid)?;
            let entry = entry?;
            let child = relative.join(entry.file_name());
            let meta = fs::symlink_metadata(entry.path())?;
            if is_symlink_or_reparse_point(&meta) || child.components().count() > MAX_DEPTH + 1 {
                return Err(invalid());
            }
            if meta.is_dir() {
                pending.push(child);
                continue;
            }
            if !files.contains(&child) || !meta.permissions().readonly() {
                return Ok(false);
            }
            let mut input = plain_file(&source.join(child))?;
            let mut copy = plain_file(&entry.path())?;
            if input.metadata()?.len() != meta.len() {
                return Ok(false);
            }
            bytes = bytes.checked_sub(meta.len()).ok_or_else(invalid)?;
            let mut len = meta.len();
            while len > 0 {
                let n = len.min(left.len() as u64) as usize;
                input.read_exact(&mut left[..n])?;
                copy.read_exact(&mut right[..n])?;
                if left[..n] != right[..n] {
                    return Ok(false);
                }
                len -= n as u64;
            }
            found += 1;
        }
    }
    Ok(found == files.len())
}

#[cfg(unix)]
fn seal(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            seal(&entry.path())?;
        }
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o500))
}

pub(super) fn discard(dir: &Path) -> io::Result<()> {
    discard_inner(dir, MAX_DEPTH + 1)
}

fn discard_inner(dir: &Path, depth: usize) -> io::Result<()> {
    let Some(meta) = lstat_optional(dir)? else {
        return Ok(());
    };
    if is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse_point(&meta) {
            return Err(invalid());
        }
        if meta.is_dir() {
            discard_inner(&path, depth.checked_sub(1).ok_or_else(invalid)?)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    fs::remove_dir(dir)
}

pub(super) fn refresh(source: &Path, target: &Path) -> io::Result<()> {
    let mut scan = Scan {
        remaining: MAX_ENTRIES,
        bytes: MAX_BYTES,
        files: BTreeSet::new(),
    };
    scan.collect(source, Path::new(""), false)?;
    let stage = target.with_extension("new");
    let old = target.with_extension("old");
    discard(&stage)?;
    discard(&old)?;
    if current(source, target, &scan.files)? {
        return Ok(());
    }
    fs::create_dir(&stage)?;
    copy_files(source, &stage, scan.files)?;
    #[cfg(unix)]
    seal(&stage)?;
    let previous = lstat_optional(target)?;
    if let Some(meta) = &previous {
        if !meta.is_dir() || is_symlink_or_reparse_point(meta) {
            return Err(invalid());
        }
        fs::rename(target, &old)?;
    }
    if let Err(error) = fs::rename(&stage, target) {
        if previous.is_some() {
            fs::rename(&old, target)?;
        }
        return Err(error);
    }
    discard(&old)
}
