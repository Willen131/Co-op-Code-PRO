//! Blocking workspace and host filesystem RPCs after session authorization.
//! Only known workspaces accept writes, indices exclude server state and Git metadata.

use crate::{GatewayError, mobile_files_fs::is_reparse_or_symlink};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[path = "workspace_files_guard.rs"]
mod guard;
#[path = "workspace_files_project.rs"]
mod project;
use guard::{Directory, Fault, Regular};
pub(crate) use project::open_local_asset;
#[path = "workspace_files_git.rs"]
mod git;
#[path = "workspace_files_search.rs"]
mod search;
pub(crate) use search::inspect_external;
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
    if !Path::new(s).is_absolute()
        && matches!(
            Path::new(s).components().next(),
            Some(Component::Prefix(_) | Component::RootDir)
        )
    {
        return Err(denied());
    }
    #[cfg(windows)]
    for component in Path::new(s).components() {
        if let Component::Normal(name) = component {
            let name = name.to_string_lossy();
            let upper = name
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            if name.contains(':')
                || name.ends_with(['.', ' '])
                || coop_primitives::is_windows_reserved_device_name(&name)
                || matches!(upper.as_str(), "CONIN$" | "CONOUT$" | "CLOCK$")
                || ["COM", "LPT"].iter().any(|prefix| {
                    upper
                        .strip_prefix(prefix)
                        .is_some_and(|n| matches!(n, "0" | "\u{b9}" | "\u{b2}" | "\u{b3}"))
                })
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

fn relative_or_root(s: &str) -> Result<PathBuf> {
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
    Ok(path)
}

fn relative(s: &str) -> Result<PathBuf> {
    let path = relative_or_root(s)?;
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

struct Roots {
    trusted: bool,
    exclude: Option<fn(&str) -> bool>,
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
            trusted: false,
            exclude: None,
            state,
            hidden,
            public,
        })
    }

    fn excluded(&self, name: &str) -> bool {
        self.exclude.is_some_and(|exclude| exclude(name))
            || (cfg!(windows)
                && !self.trusted
                && name
                    .as_bytes()
                    .windows(2)
                    .any(|pair| pair[0] == b'~' && pair[1].is_ascii_digit()))
    }

    fn protected(&self, path: &Path) -> bool {
        const PRIVATE: &[&str] = &[
            ".coop-code", ".ssh", ".gnupg", ".aws", ".azure", ".kube", ".git-credentials",
            ".netrc", "_netrc", "credentials", "id_rsa", "id_ed25519", "id_ecdsa", "id_dsa",
        ];
        path.components().any(|component| {
            let Component::Normal(name) = component else { return false };
            PRIVATE.iter().any(|blocked| name.eq_ignore_ascii_case(blocked))
        })
            || path.starts_with("/proc")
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

    fn registered(&self, root: &Path, db: &SqliteKernel) -> Result<bool> {
        if root.parent().is_none() {
            return Ok(false);
        }
        let contains = |p: &Path| {
            Directory::open(p)
                .is_ok_and(|dir| dir.path.parent().is_some() && root.starts_with(dir.path))
        };
        if let Some(home) = self.state.parent()
            && contains(&home.join("worktrees"))
        {
            return Ok(true);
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
                return Ok(true);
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
                // Windows canonicalize persists verbatim drive paths. Only
                // normalize stored roots, never client-supplied device paths.
                let path = expand(&coop_primitives::strip_win32_verbatim_prefix(&s)).ok()?;
                path.is_absolute().then(|| (id, normalized(&path)))
            })
            .collect();
        if projects.values().any(|p| contains(p)) {
            return Ok(true);
        }
        let worktrees = rows("SELECT DISTINCT project_id, json_extract(payload_json, '$.worktreePath')
                              FROM orchestration_v2_projection_threads
                              WHERE deleted_at IS NULL AND json_type(payload_json, '$.worktreePath')='text'")?;
        for (id, path) in worktrees {
            if let Some(project) = projects.get(&id)
                && validate_path(&path).is_ok()
                && Path::new(&path).is_absolute()
                && let Ok(Directory { path: real, .. }) =
                    Directory::open(&normalized(Path::new(&path)))
                && real.parent().is_some()
                && root.starts_with(&real)
                && git::listed_worktree(project, &real)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn cwd(raw: &str, default_cwd: &str) -> Result<PathBuf> {
    let path = expand(raw)?;
    let cwd = if path.is_absolute() {
        path
    } else {
        expand(default_cwd)?.join(path)
    };
    if !cwd.is_absolute() {
        return Err(invalid("cwd"));
    }
    Ok(normalized(&cwd))
}

/// Internal callers have no authority to opt in to host browsing or hard links.
pub fn dispatch(
    method: &str,
    payload: &Value,
    default_cwd: &str,
    sqlite: &SqliteKernel,
) -> Result<Value> {
    dispatch_inner(method, payload, default_cwd, sqlite, Roots::load(sqlite)?)
}

pub(crate) fn dispatch_session(
    method: &str,
    payload: &Value,
    default_cwd: &str,
    sqlite: &SqliteKernel,
    session: &crate::auth::AuthenticatedSession,
) -> Result<Value> {
    if session.is_mobile_access || session.is_mcp_client {
        return Err(denied());
    }
    crate::rpc_permissions::authorize(method, payload, session)?;
    let mut roots = Roots::load(sqlite)?;
    roots.trusted = true;
    dispatch_inner(method, payload, default_cwd, sqlite, roots)
}

fn dispatch_inner(
    method: &str,
    payload: &Value,
    default_cwd: &str,
    sqlite: &SqliteKernel,
    roots: Roots,
) -> Result<Value> {
    match method {
        "filesystem.getMetadata" => metadata(payload, &roots),
        "filesystem.browse" => browse(payload, default_cwd, &roots),
        "projects.readFile" | "projects.writeFile" => project::file(
            payload,
            default_cwd,
            sqlite,
            &roots,
            method == "projects.writeFile",
        ),
        "projects.listEntries"
        | "projects.searchEntries"
        | "projects.listIgnoredFiles"
        | "projects.searchContents" => {
            let cwd = cwd(string(payload, "cwd", usize::MAX)?.trim(), default_cwd)?;
            let directory = Directory::open(&cwd).map_err(Fault::gateway)?;
            let root = &directory.path;
            roots.check(root)?;
            if !roots.registered(root, sqlite)? {
                if roots.trusted
                    && method == "projects.listEntries"
                    && payload.get("directoryPath").is_some()
                {
                    return search::host_children(
                        root,
                        &roots,
                        string(payload, "directoryPath", usize::MAX)?.trim(),
                    );
                }
                return Err(denied());
            }
            if method == "projects.listIgnoredFiles" {
                git::ignored_files(payload, root, &roots)
            } else {
                search::entries(method, payload, root, &roots)
            }
        }
        _ => Err(GatewayError::UnknownMethod {
            method: method.into(),
        }),
    }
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
    let directory = Directory::open(parent).map_err(Fault::gateway)?;
    roots.check(&directory.path)?;
    let mut names = Vec::new();
    match directory.entries() {
        Ok(entries) => {
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.trim().is_empty()
                    || !name.to_lowercase().starts_with(&prefix)
                    || validate_path(&name).is_err()
                    || roots.protected(&directory.path.join(&name))
                {
                    continue;
                }
                if entry
                    .metadata()
                    .is_ok_and(|m| m.is_dir() && !is_reparse_or_symlink(&m))
                {
                    names.push(name);
                }
            }
        }
        Err(GatewayError::Forbidden { .. }) => (),
        Err(e) => return Err(e),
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
    let path = normalized(&path);
    let parent = path.parent().map(Directory::open).transpose().ok()?;
    if let Some(dir) = &parent {
        roots.check(&dir.path.join(path.file_name()?)).ok()?;
    }
    let stat = fs::symlink_metadata(&path).ok()?;
    if is_reparse_or_symlink(&stat) {
        return None;
    }
    if stat.is_dir() {
        let dir = Directory::open(&path).ok()?;
        roots.check(&dir.path).ok()?;
        return Some(json!({"kind":"directory"}));
    }
    if !stat.is_file() {
        return Some(json!({"kind":"other"}));
    }
    let mut opened = Regular::open(roots, &path, false).ok()?;
    let mut result = json!({"kind":"file","byteLength":opened.id.size});
    let mut buf = [0u8; 512];
    if path.extension().is_none()
        && opened.id.size > 0
        && let Ok(n) = opened.file.read(&mut buf)
        && let Some(mime) = mime(&buf[..n])
    {
        result["mimeType"] = json!(mime);
    }
    opened.verify().ok()?;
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
