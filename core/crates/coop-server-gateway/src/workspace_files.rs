//! @layer L3
//! @purpose Blocking workspace and host filesystem RPCs after session authorization.
//! @invariants Only known workspaces accept writes, indices exclude server state and Git metadata.
//! @public-surface dispatch

use crate::{
    GatewayError,
    mobile_files_fs::{is_reparse_or_symlink, open_regular_nofollow},
};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

#[path = "workspace_files_git.rs"]
mod git;
#[path = "workspace_files_search.rs"]
mod search;
#[cfg(test)]
#[path = "workspace_files_tests.rs"]
mod tests;

type Result<T> = std::result::Result<T, GatewayError>;

fn invalid(field: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: format!("Invalid {field}"),
    }
}
fn denied() -> GatewayError {
    GatewayError::Forbidden {
        reason: "Path is outside the allowed workspace or protected".into(),
    }
}
fn io_error(err: io::Error) -> GatewayError {
    match err.kind() {
        io::ErrorKind::NotFound => GatewayError::NotFound {
            reason: err.to_string(),
        },
        io::ErrorKind::PermissionDenied => denied(),
        _ => GatewayError::BadRequest {
            reason: err.to_string(),
        },
    }
}
fn string<'a>(p: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    p[key]
        .as_str()
        .filter(|s| s.encode_utf16().count() <= max)
        .ok_or_else(|| invalid(key))
}
fn boolean(p: &Value, key: &str, default: Option<bool>) -> Result<bool> {
    match p.get(key) {
        Some(v) => v.as_bool(),
        None => default,
    }
    .ok_or_else(|| invalid(key))
}
fn validate_path(s: &str) -> Result<()> {
    if s.is_empty() || s.contains('\0') {
        return Err(invalid("path"));
    }
    if s.starts_with(['\\', '/']) && s[1..].starts_with(['\\', '/']) {
        return Err(denied());
    }
    #[cfg(windows)]
    for component in Path::new(s).components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy();
            if name.contains(':')
                || name.ends_with(['.', ' '])
                || coop_primitives::is_windows_reserved_device_name(&name)
                || matches!(name.to_ascii_uppercase().as_str(), "CONIN$" | "CONOUT$")
            {
                return Err(denied());
            }
        }
    }
    Ok(())
}

pub(crate) fn expand(s: &str) -> Result<PathBuf> {
    validate_path(s)?;
    if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        let home = std::env::home_dir().ok_or_else(denied)?;
        let tail = s.get(2..).unwrap_or_default();
        if tail.is_empty() {
            return Ok(home);
        }
        return Ok(home.join(relative(tail)?));
    }
    Ok(PathBuf::from(s))
}

fn relative(s: &str) -> Result<PathBuf> {
    validate_path(s)?;
    let mut path = PathBuf::new();
    for part in Path::new(s).components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::CurDir => (),
            Component::ParentDir if path.pop() => (),
            _ => return Err(denied()),
        }
    }
    if path.as_os_str().is_empty() {
        return Err(denied());
    }
    Ok(path)
}

fn normalized(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                result.pop();
            }
            Component::CurDir => (),
            _ => result.push(c),
        }
    }
    result
}
fn display_path(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| invalid("UTF-8 path"))
}
fn portable(path: &Path) -> Result<String> {
    Ok(display_path(path)?.replace(std::path::MAIN_SEPARATOR, "/"))
}

// Missing descendants inherit the real path of their nearest existing parent.
// A dangling link is an existing entry and must fail canonicalization.
fn resolve(path: &Path) -> Result<(PathBuf, bool)> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let real = ancestor.canonicalize().map_err(io_error)?;
                let rest = path.strip_prefix(ancestor).map_err(|_| denied())?;
                return Ok(if rest.as_os_str().is_empty() {
                    (real, true)
                } else {
                    (real.join(rest), false)
                });
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(io_error(err)),
        }
    }
    Err(denied())
}

struct Roots {
    state: PathBuf,
    hidden: Vec<PathBuf>,
    public: Vec<PathBuf>,
}
impl Roots {
    fn load(db: &SqliteKernel) -> Result<Self> {
        let db_path = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT file FROM pragma_database_list WHERE name='main'",
                    [],
                    |r| r.get::<_, String>(0),
                )?)
            })
            .map_err(|_| denied())?;
        let state = Path::new(&db_path)
            .parent()
            .ok_or_else(denied)?
            .canonicalize()
            .map_err(io_error)?;
        let mut hidden = vec![state.join("logs"), state.join("secrets")];
        for path in hidden.clone() {
            if let Ok(target) = path.canonicalize() {
                hidden.push(target);
            }
        }
        let public = ["attachments", "browser-artifacts"]
            .into_iter()
            .map(|name| state.join(name))
            .filter(|path| {
                fs::symlink_metadata(path)
                    .is_ok_and(|meta| meta.is_dir() && !is_reparse_or_symlink(&meta))
            })
            .collect();
        Ok(Self {
            state,
            hidden,
            public,
        })
    }

    fn protected(&self, path: &Path) -> bool {
        path.starts_with("/proc")
            || path.starts_with("/dev/fd")
            || self.hidden.iter().any(|p| path.starts_with(p))
            || (path.starts_with(&self.state) && !self.public.iter().any(|p| path.starts_with(p)))
    }

    fn check(&self, path: &Path) -> Result<()> {
        if self.protected(path) {
            Err(denied())
        } else {
            Ok(())
        }
    }

    fn workspace(&self, cwd: &Path, db: &SqliteKernel) -> Result<PathBuf> {
        let root = cwd.canonicalize().map_err(io_error)?;
        self.check(&root)?;
        if !root.is_dir() || root.parent().is_none() {
            return Err(denied());
        }
        let contains = |p: &Path| {
            p.canonicalize()
                .is_ok_and(|r| r.parent().is_some() && root.starts_with(r))
        };
        if let Some(home) = self.state.parent()
            && contains(&home.join("worktrees"))
        {
            return Ok(root);
        }
        let settings = fs::read(self.state.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or_default();
        for setting in std::iter::once(&settings["worktreesDirectory"]).chain(
            settings["previousWorktreesDirectories"]
                .as_array()
                .into_iter()
                .flatten(),
        ) {
            if let Some(s) = setting.as_str()
                && let Ok(path) = expand(s)
                && path.is_absolute()
                && contains(&normalized(&path))
            {
                return Ok(root);
            }
        }
        let rows = |sql: &str| {
            db.read(|conn| {
                let mut stmt = conn.prepare(sql)?;
                let pairs = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                Ok(pairs.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .map_err(|_| denied())
        };
        let projects = rows(
            "SELECT project_id, workspace_root FROM projection_projects WHERE deleted_at IS NULL",
        )?;
        let projects: std::collections::HashMap<_, _> = projects
            .into_iter()
            .filter_map(|(id, s)| {
                let path = expand(&s).ok()?;
                path.is_absolute().then(|| (id, normalized(&path)))
            })
            .collect();
        if projects.values().any(|p| contains(p)) {
            return Ok(root);
        }
        let worktrees = rows("SELECT DISTINCT project_id, json_extract(payload_json, '$.worktreePath')
                              FROM orchestration_v2_projection_threads
                              WHERE deleted_at IS NULL AND json_type(payload_json, '$.worktreePath')='text'")?;
        for (id, path) in worktrees {
            if let Some(project) = projects.get(&id)
                && validate_path(&path).is_ok()
                && Path::new(&path).is_absolute()
                && let Ok(real) = normalized(Path::new(&path)).canonicalize()
                && real.parent().is_some()
                && root.starts_with(&real)
                && git::listed_worktree(project, &real)
            {
                return Ok(root);
            }
        }
        Err(denied())
    }
}

/// The gateway checks filesystem scopes and mobile restrictions before calling this on a blocking worker.
pub fn dispatch(
    method: &str,
    payload: &Value,
    default_cwd: &str,
    sqlite: &SqliteKernel,
) -> Result<Value> {
    let roots = Roots::load(sqlite)?;
    match method {
        "filesystem.getMetadata" => metadata(payload, &roots),
        "filesystem.browse" => browse(payload, default_cwd, &roots),
        "projects.listEntries"
        | "projects.searchEntries"
        | "projects.listIgnoredFiles"
        | "projects.searchContents"
        | "projects.readFile"
        | "projects.writeFile" => {
            let raw = payload["cwd"]
                .as_str()
                .map(str::trim)
                .ok_or_else(|| invalid("cwd"))?;
            let cwd = expand(raw)?;
            let cwd = if cwd.is_absolute() {
                normalized(&cwd)
            } else {
                normalized(&Path::new(default_cwd).join(cwd))
            };
            if !cwd.is_absolute() {
                return Err(invalid("cwd"));
            }
            if method == "projects.readFile" {
                return read_file(payload, &cwd, &roots);
            }
            let root = roots.workspace(&cwd, sqlite)?;
            match method {
                "projects.writeFile" => write_file(payload, &root, &roots),
                "projects.listIgnoredFiles" => git::ignored_files(payload, &root, &roots),
                _ => search::entries(method, payload, &root, &roots),
            }
        }
        _ => Err(GatewayError::UnknownMethod {
            method: method.into(),
        }),
    }
}

fn read_file(p: &Value, cwd: &Path, roots: &Roots) -> Result<Value> {
    let requested = string(p, "relativePath", 512)?;
    let optional = boolean(p, "allowMissing", Some(false))?;
    let path = expand(requested)?;
    let absent = |name: &str| json!({"relativePath":name,"contents":"","byteLength":0,"truncated":false,"exists":false});
    let (name, target) = if path.is_absolute() {
        match path.canonicalize() {
            Ok(path) => (requested.to_owned(), path),
            Err(e) if optional && e.kind() == io::ErrorKind::NotFound => {
                return Ok(absent(requested));
            }
            Err(e) => return Err(io_error(e)),
        }
    } else {
        let rel = relative(requested)?;
        let name = portable(&rel)?;
        let root = match cwd.canonicalize() {
            Ok(r) => r,
            Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return Ok(absent(&name)),
            Err(e) => return Err(io_error(e)),
        };
        let (target, exists) = resolve(&root.join(rel))?;
        if !target.starts_with(&root) {
            return Err(denied());
        }
        roots.check(&target)?;
        if optional && !exists {
            return Ok(absent(&name));
        }
        (name, target)
    };
    roots.check(&target)?;
    let (file, _) = open_regular_nofollow(&target)?;
    let size = file.metadata().map_err(io_error)?.len();
    let mut bytes = Vec::new();
    const MAX: u64 = 1024 * 1024;
    file.take(MAX).read_to_end(&mut bytes).map_err(io_error)?;
    let truncated = size > MAX;
    if bytes.contains(&0) {
        return Err(invalid("binary file"));
    }
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).map_err(|_| invalid("UTF-8"))?
        }
        Err(_) => return Err(invalid("binary file")),
    };
    let contents = text.strip_prefix('\u{feff}').unwrap_or(text);
    Ok(json!({"relativePath":name,"contents":contents,"byteLength":size,"truncated":truncated}))
}

fn write_file(p: &Value, root: &Path, roots: &Roots) -> Result<Value> {
    let rel = relative(string(p, "relativePath", 512)?)?;
    let contents = p["contents"].as_str().ok_or_else(|| invalid("contents"))?;
    let named = root.join(&rel);
    let (target, exists) = resolve(&named)?;
    let parent = target.parent().ok_or_else(denied)?;
    if !target.starts_with(root) || git::is_metadata(&named)? || git::is_metadata(&target)? {
        return Err(denied());
    }
    roots.check(&target)?;
    roots.check(parent)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(!exists);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        options.custom_flags(0o400000 | 0o4000); // O_NOFOLLOW | O_NONBLOCK
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        options.custom_flags(0x0100 | 0x0004);
    }
    let mut bom = [0u8; 3];
    let keep_bom = if exists {
        let (mut file, _) = open_regular_nofollow(&target)?;
        !contents.starts_with('\u{feff}')
            && file.read_exact(&mut bom).is_ok()
            && bom == [0xef, 0xbb, 0xbf]
    } else {
        false
    };
    fs::create_dir_all(parent).map_err(io_error)?;
    if parent.canonicalize().map_err(io_error)? != parent {
        return Err(denied());
    }
    let mut file = options.open(&target).map_err(io_error)?;
    let meta = file.metadata().map_err(io_error)?;
    if !meta.is_file()
        || is_reparse_or_symlink(&meta)
        || target.canonicalize().map_err(io_error)? != target
    {
        return Err(denied());
    }
    file.set_len(0).map_err(io_error)?;
    if keep_bom {
        file.write_all(&bom).map_err(io_error)?;
    }
    file.write_all(contents.as_bytes()).map_err(io_error)?;
    Ok(json!({"relativePath":portable(&rel)?}))
}

fn browse(p: &Value, default_cwd: &str, roots: &Roots) -> Result<Value> {
    let partial = string(p, "partialPath", 512)?.trim();
    let mut target = expand(partial)?;
    let cwd = if p.get("cwd").is_some() {
        Some(expand(string(p, "cwd", 512)?.trim())?)
    } else {
        None
    };
    if !target.is_absolute() {
        if !cfg!(windows) && partial.as_bytes().get(1) == Some(&b':') {
            return Err(invalid("windows_path_unsupported"));
        }
        let explicit = matches!(partial, "." | "..")
            || ["./", "../", ".\\", "..\\"]
                .iter()
                .any(|prefix| partial.starts_with(prefix));
        let base = if explicit {
            cwd.as_deref()
                .ok_or_else(|| invalid("current_project_required"))?
        } else {
            Path::new(default_cwd)
        };
        target = base.join(target);
    }
    if !target.is_absolute() {
        return Err(invalid("partialPath"));
    }
    let target = normalized(&target);
    let (parent, prefix) = if partial == "~" || partial.ends_with(['\\', '/']) {
        (target.as_path(), String::new())
    } else {
        (
            target.parent().unwrap_or(&target),
            target
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_lowercase(),
        )
    };
    let real = parent.canonicalize().map_err(io_error)?;
    roots.check(&real)?;
    let mut names = Vec::new();
    match fs::read_dir(&real) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.trim().is_empty()
                    || !name.to_lowercase().starts_with(&prefix)
                    || roots.protected(&entry.path())
                {
                    continue;
                }
                if entry
                    .file_type()
                    .is_ok_and(|t| t.is_dir() && !t.is_symlink())
                {
                    names.push(name);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => (),
        Err(e) => return Err(io_error(e)),
    }
    names.sort_by_cached_key(|name| name.to_lowercase());
    let entries = names
        .iter()
        .map(|name| json!({"name":name,"fullPath":parent.join(name)}))
        .collect::<Vec<_>>();
    Ok(json!({"parentPath":parent,"entries":entries}))
}

fn metadata(p: &Value, roots: &Roots) -> Result<Value> {
    let paths = p["paths"]
        .as_array()
        .filter(|a| (1..=64).contains(&a.len()))
        .ok_or_else(|| invalid("paths"))?;
    let mut entries = Vec::with_capacity(paths.len());
    for raw in paths {
        let s = raw
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 512)
            .ok_or_else(|| invalid("paths"))?;
        entries.push(metadata_one(s, roots).unwrap_or(Value::Null));
    }
    Ok(json!({"entries":entries}))
}
fn metadata_one(s: &str, roots: &Roots) -> Option<Value> {
    let path = expand(s).ok()?;
    if !path.is_absolute() {
        return None;
    }
    let real = path.canonicalize().ok()?;
    roots.check(&real).ok()?;
    let stat = real.metadata().ok()?;
    if stat.is_dir() {
        return Some(json!({"kind":"directory"}));
    }
    if !stat.is_file() {
        return Some(json!({"kind":"other"}));
    }
    let mut result = json!({"kind":"file","byteLength":stat.len()});
    let mut buf = [0u8; 512];
    if path.extension().is_none()
        && stat.len() > 0
        && let Ok((mut file, _)) = open_regular_nofollow(&real)
        && let Ok(n) = file.read(&mut buf)
        && let Some(mime) = mime(&buf[..n])
    {
        result["mimeType"] = json!(mime);
    }
    Some(result)
}
fn mime(bytes: &[u8]) -> Option<&'static str> {
    for (signature, kind) in [
        (&b"\x89PNG\r\n\x1a\n"[..], "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"PK\x03\x04", "application/zip"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"%PDF-", "application/pdf"),
        (b"SQLite format 3\0", "application/vnd.sqlite3"),
    ] {
        if bytes.starts_with(signature) {
            return Some(kind);
        }
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    if bytes.starts_with(b"#!") {
        for word in std::str::from_utf8(bytes)
            .ok()?
            .lines()
            .next()?
            .split(|c: char| !c.is_alphanumeric() && c != '_')
        {
            match word {
                "node" | "nodejs" => return Some("text/javascript"),
                "ruby" => return Some("text/x-ruby"),
                "sh" | "bash" | "zsh" | "fish" => return Some("text/x-shellscript"),
                s if s.trim_end_matches(|c: char| c.is_ascii_digit()) == "python" => {
                    return Some("text/x-python");
                }
                _ => (),
            }
        }
    }
    None
}
