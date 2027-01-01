//! Filesystem identity, symlink/reparse rejection, `O_NOFOLLOW` open, MIME sniffing, and post-read TOCTOU verification
//! Rejects private names, symlinks/junctions, `nlink != 1`, and any `dev.ino.size.ctimeNs.mtimeNs` drift during read

use std::fs::{self, File, Metadata};
use std::path::Path;

use coop_primitives::is_windows_reserved_device_name;

use crate::GatewayError;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

#[cfg(windows)]
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct WinFileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    dw_file_attributes: u32,
    ft_creation_time: WinFileTime,
    ft_last_access_time: WinFileTime,
    ft_last_write_time: WinFileTime,
    dw_volume_serial_number: u32,
    n_file_size_high: u32,
    n_file_size_low: u32,
    n_number_of_links: u32,
    n_file_index_high: u32,
    n_file_index_low: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandle(
        h_file: *mut core::ffi::c_void,
        lp_file_information: *mut ByHandleFileInformation,
    ) -> i32;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) size: u64,
    pub(crate) ctime_ns: u128,
    pub(crate) mtime_ns: u128,
    pub(crate) nlink: u64,
}

impl FileIdentity {
    pub(crate) fn revision(&self) -> String {
        format!(
            "{}.{}.{}.{}.{}",
            self.dev, self.ino, self.size, self.ctime_ns, self.mtime_ns
        )
    }

    pub(crate) fn same_file(&self, other: &Self) -> bool {
        self.dev == other.dev
            && self.ino == other.ino
            && self.size == other.size
            && self.ctime_ns == other.ctime_ns
            && self.mtime_ns == other.mtime_ns
    }
}

/// Classify names before probing the filesystem. Dot names also need a type check.
pub fn is_private_name(name: &str) -> bool {
    let normalized = name.trim_end_matches(['.', ' ']);
    if normalized.is_empty() || name.contains(['~', ':', '/', '\\', '\0']) {
        return true;
    }
    if normalized.starts_with('.') {
        let lower = normalized.to_ascii_lowercase();
        return !matches!(
            lower.as_str(),
            ".github"
                | ".gitignore"
                | ".gitattributes"
                | ".gitmodules"
                | ".editorconfig"
                | ".dockerignore"
                | ".prettierignore"
                | ".eslintignore"
                | ".stylelintignore"
                | ".npmignore"
                | ".prettierrc"
                | ".eslintrc"
                | ".browserslistrc"
                | ".nvmrc"
                | ".node-version"
                | ".python-version"
                | ".ruby-version"
                | ".tool-versions"
                | ".env.example"
                | ".env.sample"
                | ".env.template"
        ) && !matches!(
            lower.rsplit_once('.'),
            Some((
                ".prettierrc" | ".eslintrc",
                "json" | "yml" | "yaml" | "js" | "cjs" | "mjs"
            ))
        );
    }
    if is_windows_reserved_device_name(name) || is_windows_reserved_device_name(normalized) {
        return true;
    }
    const BLOCKED_NAMES: &[&str] = &[
        "appdata",
        "library",
        "proc",
        "sys",
        "dev",
        "credentials",
        "secrets",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        "id_dsa",
        "authorized_keys",
    ];
    if BLOCKED_NAMES
        .iter()
        .any(|blocked| normalized.eq_ignore_ascii_case(blocked))
    {
        return true;
    }
    const BLOCKED_EXTS: &[&str] = &[
        "key",
        "pem",
        "pfx",
        "p12",
        "kdbx",
        "sqlite",
        "sqlite-wal",
        "sqlite-shm",
    ];
    normalized
        .rsplit_once('.')
        .is_some_and(|(_, ext)| BLOCKED_EXTS.iter().any(|b| ext.eq_ignore_ascii_case(b)))
}

pub(crate) fn matches_mobile_entry_type(name: &str, directory: bool) -> bool {
    !name.starts_with('.')
        || directory
            == name
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(".github")
}

pub fn sniff_file_mime(prefix: &[u8]) -> &'static str {
    if prefix.len() >= 8 && prefix[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        "image/png"
    } else if prefix.len() >= 3 && prefix[..3] == [0xff, 0xd8, 0xff] {
        "image/jpeg"
    } else if prefix.len() >= 6 && (&prefix[..6] == b"GIF87a" || &prefix[..6] == b"GIF89a") {
        "image/gif"
    } else if prefix.len() >= 12 && &prefix[..4] == b"RIFF" && &prefix[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

pub(crate) fn is_reparse_or_symlink(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(windows)]
fn filetime_to_ns(ft: WinFileTime) -> u128 {
    let ticks = (u64::from(ft.dw_high_date_time) << 32) | u64::from(ft.dw_low_date_time);
    u128::from(ticks) * 100
}

#[cfg(windows)]
fn win32_file_identity_from_handle(file: &File) -> Result<FileIdentity, GatewayError> {
    use std::os::windows::io::AsRawHandle as _;
    let mut info = ByHandleFileInformation::default();
    // SAFETY: `file.as_raw_handle()` is an open OS file handle and `info` is a valid out-pointer.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return Err(GatewayError::NotFound {
            reason: String::from("GetFileInformationByHandle failed"),
        });
    }
    if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(GatewayError::NotFound {
            reason: String::from("opened handle is a reparse point"),
        });
    }
    let size = (u64::from(info.n_file_size_high) << 32) | u64::from(info.n_file_size_low);
    let ino = (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low);
    Ok(FileIdentity {
        dev: u64::from(info.dw_volume_serial_number),
        ino,
        size,
        ctime_ns: filetime_to_ns(info.ft_creation_time),
        mtime_ns: filetime_to_ns(info.ft_last_write_time),
        nlink: u64::from(info.n_number_of_links),
    })
}

#[cfg(not(windows))]
pub(crate) fn file_identity_from_metadata(path: &Path, meta: &Metadata) -> FileIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let _ = path;
        let ctime_ns = u128::try_from(meta.ctime()).unwrap_or(0) * 1_000_000_000
            + u128::try_from(meta.ctime_nsec()).unwrap_or(0);
        let mtime_ns = u128::try_from(meta.mtime()).unwrap_or(0) * 1_000_000_000
            + u128::try_from(meta.mtime_nsec()).unwrap_or(0);
        FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            ctime_ns,
            mtime_ns,
            nlink: meta.nlink(),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        FileIdentity {
            dev: 0,
            ino: 0,
            size: meta.len(),
            ctime_ns: 0,
            mtime_ns: 0,
            nlink: 1,
        }
    }
}

pub(crate) fn file_identity_from_open_file(
    path: &Path,
    file: &File,
    fd_meta: &Metadata,
) -> Result<FileIdentity, GatewayError> {
    #[cfg(windows)]
    {
        let _ = (path, fd_meta);
        win32_file_identity_from_handle(file)
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        Ok(file_identity_from_metadata(path, fd_meta))
    }
}

#[cfg(unix)]
pub(crate) fn open_nofollow(path: &Path) -> std::io::Result<File> {
    crate::unix_file::open_nofollow(rustix::fs::CWD, path, rustix::fs::OFlags::RDONLY)
}

#[cfg(not(unix))]
pub(crate) fn open_nofollow(path: &Path) -> std::io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

pub(crate) fn open_regular_nofollow(path: &Path) -> Result<(File, FileIdentity), GatewayError> {
    let sym_meta = fs::symlink_metadata(path).map_err(|_| GatewayError::NotFound {
        reason: String::from("shared file not found"),
    })?;
    if is_reparse_or_symlink(&sym_meta) || !sym_meta.is_file() {
        return Err(GatewayError::NotFound {
            reason: String::from("shared file must be a regular non-symlink file"),
        });
    }
    let file = open_nofollow(path).map_err(|_| GatewayError::NotFound {
        reason: String::from("failed to open shared file"),
    })?;
    let fd_meta = file.metadata().map_err(|_| GatewayError::NotFound {
        reason: String::from("failed to stat open file handle"),
    })?;
    if is_reparse_or_symlink(&fd_meta) || !fd_meta.is_file() {
        return Err(GatewayError::NotFound {
            reason: String::from("opened handle is not a regular file"),
        });
    }
    let id = file_identity_from_open_file(path, &file, &fd_meta)?;
    if id.nlink != 1 {
        return Err(GatewayError::NotFound {
            reason: String::from("hardlinked files (nlink != 1) are rejected"),
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if sym_meta.file_size() != id.size
            || u128::from(sym_meta.creation_time()) * 100 != id.ctime_ns
            || u128::from(sym_meta.last_write_time()) * 100 != id.mtime_ns
        {
            return Err(GatewayError::NotFound {
                reason: String::from("file changed during open (TOCTOU)"),
            });
        }
    }
    #[cfg(not(windows))]
    {
        let sym_id = file_identity_from_metadata(path, &sym_meta);
        if !id.same_file(&sym_id) {
            return Err(GatewayError::NotFound {
                reason: String::from("file changed during open (TOCTOU)"),
            });
        }
    }
    Ok((file, id))
}

pub(crate) fn verify_post_read_toctou(
    canon_root: &Path,
    file_path: &Path,
    file: &File,
    before_id: &FileIdentity,
) -> Result<(), GatewayError> {
    let after_fd_meta = file.metadata().map_err(|_| GatewayError::NotFound {
        reason: String::from("post-read fd stat failed"),
    })?;
    let after_fd_id = file_identity_from_open_file(file_path, file, &after_fd_meta)?;
    if !after_fd_id.same_file(before_id) || after_fd_id.nlink != 1 {
        return Err(GatewayError::NotFound {
            reason: String::from("file modified during read (TOCTOU fd mismatch)"),
        });
    }
    let after_path_meta = fs::symlink_metadata(file_path).map_err(|_| GatewayError::NotFound {
        reason: String::from("file disappeared during read (TOCTOU)"),
    })?;
    if is_reparse_or_symlink(&after_path_meta) || !after_path_meta.is_file() {
        return Err(GatewayError::NotFound {
            reason: String::from("file replaced with non-regular entry during read"),
        });
    }
    #[cfg(windows)]
    let after_path_id = {
        let reopened = open_nofollow(file_path).map_err(|_| GatewayError::NotFound {
            reason: String::from("post-read path reopen failed (TOCTOU)"),
        })?;
        win32_file_identity_from_handle(&reopened)?
    };
    #[cfg(not(windows))]
    let after_path_id = file_identity_from_metadata(file_path, &after_path_meta);
    if !after_path_id.same_file(before_id) || after_path_id.nlink != 1 {
        return Err(GatewayError::NotFound {
            reason: String::from("file replaced at path during read (TOCTOU)"),
        });
    }
    let after_canon = fs::canonicalize(file_path).map_err(|_| GatewayError::NotFound {
        reason: String::from("post-read canonicalize failed"),
    })?;
    if after_canon != file_path || !crate::workspace_roots::path_within(&after_canon, canon_root) {
        return Err(GatewayError::NotFound {
            reason: String::from("canonical path shifted during read (TOCTOU)"),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{is_private_name, open_regular_nofollow};

    #[test]
    fn private_name_trims_trailing_dots_spaces_and_rejects_short_names() {
        for blocked in [
            "id_rsa.",
            "id_rsa   ",
            "secrets. ",
            "cert.pem.",
            "state.sqlite ",
            "CON. ",
            "AUTHOR~1",
            "ID_ED2~1",
            "...",
            "   ",
        ] {
            assert!(is_private_name(blocked), "`{blocked}` must be blocked");
        }
        assert!(!is_private_name("bundle.bin"));
        assert!(!is_private_name("report_v2.txt"));
    }

    #[test]
    fn open_regular_nofollow_reads_os_file_identity_and_rejects_hardlinks()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("coop-mfs-hardlink-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let original = dir.join("single.txt");
        let link = dir.join("alias.txt");
        fs::write(&original, b"hello")?;

        let (_file, id) = open_regular_nofollow(&original)?;
        assert_eq!(id.nlink, 1);
        assert_eq!(id.size, 5);
        #[cfg(any(unix, windows))]
        assert!(id.dev != 0 || id.ino != 0);

        fs::hard_link(&original, &link)?;
        assert!(
            open_regular_nofollow(&original).is_err(),
            "hardlinked file (nlink == 2) must be rejected"
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
