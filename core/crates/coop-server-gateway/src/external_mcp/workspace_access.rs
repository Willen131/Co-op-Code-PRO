//! Validate project and relative paths
//! Whitelisted drives never override protected names or symlink checks.
use super::*;

fn norm_key(path: &Path) -> String {
    let mut s = strip_verbatim(path)
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    #[cfg(windows)]
    s.make_ascii_lowercase();
    s
}
fn key_within(candidate: &str, base: &str) -> bool {
    candidate == base
        || (base == "/" && candidate.starts_with('/'))
        || candidate
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}
fn is_git_segment(seg: &str) -> bool {
    let base = seg
        .split(':')
        .next()
        .unwrap_or_default()
        .trim_end_matches(['.', ' ']);
    base.eq_ignore_ascii_case(".git") || base.eq_ignore_ascii_case("git~1")
}
const WINDOWS_SYSTEM_DIRS: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "system volume information",
    "$recycle.bin",
    "recovery",
    "perflogs",
];

pub(in crate::external_mcp) fn protected_name(seg: &str) -> bool {
    let name = seg.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    is_git_segment(seg)
        || (cfg!(windows) && WINDOWS_SYSTEM_DIRS.contains(&name.as_str()))
        || name.starts_with(".env")
        || name.starts_with(".coop-edit-")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || matches!(
            name.as_str(),
            "~" | ".git"
                | ".netrc"
                | "_netrc"
                | ".npmrc"
                | ".pypirc"
                | ".git-credentials"
                | ".gitconfig"
                | ".bash_history"
                | ".zsh_history"
                | ".authinfo"
                | "id_rsa"
                | "id_dsa"
                | "id_ecdsa"
                | "id_ed25519"
                | "credentials.json"
                | "auth.json"
                | "secrets.json"
                | "secrets"
                | "userdata"
                | "ntuser.dat"
                | "pagefile.sys"
                | "hiberfil.sys"
                | "swapfile.sys"
                | ".coop-code"
                | ".ssh"
                | ".aws"
                | ".gnupg"
                | ".config"
                | ".codex"
                | ".claude"
                | ".gemini"
                | ".kube"
                | ".azure"
                | ".docker"
                | ".cursor"
                | ".opencode"
                | ".kiro"
                | ".gpg"
                | ".local"
                | ".pki"
                | ".password-store"
                | ".mozilla"
                | "cookies"
                | "application data"
                | "local settings"
                | "appdata"
                | "credentials"
        )
}
fn validate_segment(seg: &str) -> Result<(), McpError> {
    if seg.is_empty() || seg.contains('\0') || seg.chars().any(char::is_control) {
        return Err(forbidden("Path contains invalid characters."));
    }
    if seg == "~"
        || (cfg!(unix) && seg.contains('\\'))
        || is_git_segment(seg)
        || is_windows_reserved_device_name(seg)
        || matches!(seg.to_ascii_uppercase().as_str(), "CONIN$" | "CONOUT$")
    {
        return Err(forbidden("Path contains a reserved or protected segment."));
    }
    #[cfg(windows)]
    if seg.contains(':')
        || seg.ends_with(['.', ' '])
        || seg
            .as_bytes()
            .windows(2)
            .any(|p| p[0] == b'~' && p[1].is_ascii_digit())
    {
        return Err(forbidden("Path contains an invalid Windows filename."));
    }
    Ok(())
}
fn validate_raw_abs_path(raw: &str) -> Result<(), McpError> {
    if raw.is_empty()
        || raw.len() > MAX_PATH_LEN
        || raw.contains('\0')
        || raw.chars().any(char::is_control)
    {
        return Err(error("Invalid workspace path."));
    }
    let b = raw.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/') {
        return Err(forbidden("UNC and device paths are forbidden."));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(error("Workspace path must be an absolute path."));
    }
    for comp in path.components() {
        match comp {
            Component::Prefix(p) if !matches!(p.kind(), Prefix::Disk(_)) => {
                return Err(forbidden("UNC and device paths are forbidden."));
            }
            Component::ParentDir => return Err(forbidden("Path traversal is forbidden.")),
            Component::Normal(s) => {
                validate_segment(s.to_str().ok_or_else(|| forbidden("Non-UTF-8 path."))?)?
            }
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
        }
    }
    Ok(())
}
pub(in crate::external_mcp) fn check_no_symlink_ancestors(path: &Path) -> Result<(), McpError> {
    for ancestor in path.ancestors() {
        if ancestor.parent().is_none() {
            break;
        }
        #[cfg(target_os = "macos")]
        if matches!(ancestor.to_str(), Some("/var" | "/tmp")) {
            continue;
        }
        if is_reparse_or_symlink(&fs::symlink_metadata(ancestor).map_err(fs_error)?) {
            return Err(forbidden(
                "Symlinks and reparse points are not allowed in workspace paths.",
            ));
        }
    }
    Ok(())
}

fn non_system_drive_root(canon: &Path) -> bool {
    if !cfg!(windows) || canon.parent().is_some() {
        return false;
    }
    let path = strip_verbatim(canon);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    matches!(prefix.kind(), Prefix::Disk(_))
        && std::env::var("SystemDrive").is_ok_and(|system| {
            !system
                .trim_end_matches(['/', '\\'])
                .eq_ignore_ascii_case(&norm_key(canon))
        })
}

fn is_blocked_directory(canon: &Path, shell_home: &Path, allow_managed_wt: bool) -> bool {
    if canon.parent().is_none() && !non_system_drive_root(canon) {
        return true;
    }
    let cand = norm_key(canon);
    let temp = std::env::temp_dir().canonicalize().ok();
    let home_real = shell_home
        .canonicalize()
        .unwrap_or_else(|_| shell_home.to_path_buf());
    if temp.as_deref().is_some_and(|p| cand == norm_key(p))
        || cand == norm_key(&home_real)
        || ["userdata", "logs", "secrets"].iter().any(|sub| {
            let p = home_real.join(sub);
            key_within(&cand, &norm_key(&p))
                || p.canonicalize()
                    .ok()
                    .is_some_and(|r| key_within(&cand, &norm_key(&r)))
        })
    {
        return true;
    }
    let in_managed_wt = allow_managed_wt
        && ["worktrees", "scratch"].iter().any(|sub| {
            let k = norm_key(&home_real.join(sub));
            cand != k && key_within(&cand, &k)
        });
    // Only the actual managed home and the AppData ancestor of Temp get exceptions.
    for ancestor in canon.ancestors() {
        let Some(name) = ancestor.file_name() else {
            continue;
        };
        let Some(name) = name.to_str() else {
            return true;
        };
        if !protected_name(name)
            || (in_managed_wt
                && name.eq_ignore_ascii_case(".coop-code")
                && ancestor == home_real.as_path())
            || (name.eq_ignore_ascii_case("AppData")
                && temp
                    .as_ref()
                    .is_some_and(|tmp| tmp.starts_with(ancestor) && canon.starts_with(tmp)))
        {
            continue;
        }
        return true;
    }
    const UNIX_SYS: &[&str] = &[
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/boot",
        "/root",
        "/sbin",
        "/bin",
        "/lib",
        "/lib64",
        "/usr",
        "/run",
        "/var/run",
        "/var/log",
        "/var/lib",
        "/System",
        "/Library",
        "/private/etc",
        "/private/var/log",
        "/private/var/db",
        "/private/var/run",
    ];
    if UNIX_SYS.iter().any(|b| key_within(&cand, b))
        || matches!(
            cand.as_str(),
            "/tmp" | "/private/tmp" | "/var" | "/private/var"
        )
        || (cfg!(windows) && cand.get(1..) == Some(":/users"))
        || [
            "WINDIR",
            "SystemRoot",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
        ]
        .iter()
        .any(|var| {
            std::env::var(var)
                .ok()
                .and_then(|v| Path::new(&v).canonicalize().ok())
                .is_some_and(|r| key_within(&cand, &norm_key(&r)))
        })
    {
        return true;
    }
    if let Some(user_home) = std::env::home_dir() {
        let user_real = user_home.canonicalize().unwrap_or(user_home);
        if cand == norm_key(&user_real) || key_within(&cand, &norm_key(&user_real.join("Library")))
        {
            return true;
        }
    }
    false
}

pub(super) fn validate_workspace_path(
    shell_home: &Path,
    allowed_roots: &[PathBuf],
    raw: &str,
    allow_managed_wt: bool,
) -> Result<PathBuf, McpError> {
    validate_raw_abs_path(raw)?;
    let path = Path::new(raw);
    let meta = fs::symlink_metadata(path).map_err(fs_error)?;
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(forbidden(
            "Workspace path must be an existing non-symlink directory.",
        ));
    }
    check_no_symlink_ancestors(path)?;
    let canon = path.canonicalize().map_err(fs_error)?;
    #[cfg(windows)]
    if !matches!(canon.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    {
        return Err(forbidden("Workspace must resolve to a local drive."));
    }
    if canon.parent().is_none() && !allowed_roots.is_empty() {
        return Err(forbidden(
            "Select a project directory within the allowed drive.",
        ));
    }
    if !canon.is_dir() || is_blocked_directory(&canon, shell_home, allow_managed_wt) {
        return Err(forbidden(
            "Workspace path is in a protected or system directory.",
        ));
    }
    if !allowed_roots.is_empty()
        && !allowed_roots
            .iter()
            .filter(|r| r.is_absolute() && check_no_symlink_ancestors(r).is_ok())
            .filter_map(|r| r.canonicalize().ok())
            .any(|r| canon.starts_with(r))
    {
        return Err(forbidden("Workspace path is outside allowed_roots."));
    }
    Ok(canon)
}

pub(super) fn safe_relative_path(
    canon_root: &Path,
    raw: &str,
    allow_empty: bool,
) -> Result<(PathBuf, String), McpError> {
    validate_relative(canon_root, raw, allow_empty, false)
}

pub(in crate::external_mcp) fn edit_path(root: &Path, raw: &str) -> Result<PathBuf, McpError> {
    check_no_symlink_ancestors(root)?;
    let (rel, _) = validate_relative(root, raw, false, true)?;
    Ok(root.join(rel))
}

fn validate_relative(
    canon_root: &Path,
    raw: &str,
    allow_empty: bool,
    allow_new: bool,
) -> Result<(PathBuf, String), McpError> {
    if raw.len() > MAX_REL_PATH_LEN || raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(error("Invalid relative path."));
    }
    let trimmed = raw.trim();
    if trimmed.starts_with(['~', '/', '\\']) || Path::new(trimmed).is_absolute() {
        return Err(forbidden("Path must be relative to the workspace root."));
    }
    let (mut rel, mut parts) = (PathBuf::new(), Vec::new());
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| forbidden("Non-UTF-8 path."))?;
                validate_segment(s)?;
                if protected_name(s) {
                    return Err(forbidden("Protected workspace entry"));
                }
                rel.push(s);
                parts.push(s.to_owned());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(forbidden("Path traversal or absolute path is forbidden."));
            }
        }
    }
    if parts.is_empty() {
        return if allow_empty {
            Ok((PathBuf::new(), String::new()))
        } else {
            Err(error("`path` is required."))
        };
    }
    let mut cur = canon_root.to_path_buf();
    for seg in &parts {
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Err(e) if allow_new && e.kind() == io::ErrorKind::NotFound => {
                return Ok((rel, parts.join("/")));
            }
            result => result.map_err(fs_error)?,
        };
        if is_reparse_or_symlink(&meta) {
            return Err(forbidden("Symlinks and reparse points are not followed."));
        }
    }
    if !cur
        .canonicalize()
        .map_err(fs_error)?
        .starts_with(canon_root)
    {
        return Err(forbidden("Path escapes workspace root."));
    }
    Ok((rel, parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_entries_are_excluded_before_inspection() {
        for name in [
            ".GIT.",
            "git~1",
            ".ssh",
            ".Coop-Code",
            "appData",
            ".env.local",
            ".envSecret",
            ".npmrc",
            "id_ed25519",
            "cert.PEM",
            "secrets",
            "credentials.json",
        ] {
            assert!(protected_name(name), "{name}");
        }
        for name in ["src", ".gitignore", "README.md", "environment.ts"] {
            assert!(!protected_name(name), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn local_drive_roots_and_windows_aliases() -> Result<(), std::env::VarError> {
        let system = std::env::var("SystemDrive")?;
        assert!(!non_system_drive_root(Path::new(&format!("{system}\\"))));
        if !system.eq_ignore_ascii_case("F:") {
            assert!(non_system_drive_root(Path::new(r"F:\")));
            assert!(non_system_drive_root(Path::new(r"\\?\F:\")));
        }
        assert!(!non_system_drive_root(Path::new(r"\\host\share\")));
        for alias in ["PROGRA~1", "COOP-C~1", "file:stream", "name."] {
            assert!(validate_segment(alias).is_err());
        }
        Ok(())
    }
}
