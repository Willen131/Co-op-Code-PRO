//! Resolve workspace and provider skill roots.
use serde_json::{Map, Value};
use std::{
    collections::HashSet,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "provider_skills_scan.rs"]
mod scan;
pub(super) use scan::{append_discovered, logical_path, markdown, path_key};

const COMMON: &[&str] = &[
    ".codex/skills",
    ".claude/skills",
    ".agents/skills",
    ".gemini/skills",
    ".opencode/skills",
    ".cursor/skills",
    ".claw/skills",
    ".factory/skills",
];
const HOME_ONLY: &[&str] = &[
    ".gemini/config/skills",
    ".gemini/antigravity-cli/skills",
    ".config/opencode/skills",
];

pub(super) fn user_home() -> Option<PathBuf> {
    std::env::home_dir().filter(|p| valid(p))
}

pub(super) fn registry(home: &Path) -> PathBuf {
    home.join("userdata/coop-managed-skills.json")
}

pub(super) fn records(path: &Path) -> io::Result<Map<String, Value>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(e),
        Ok(m) if !m.is_file() || link(&m) => {
            return Err(io::Error::other("Invalid skill registry file"));
        }
        Ok(_) => {}
    }
    let entries: Map<String, Value> = serde_json::from_slice(&fs::read(path)?)?;
    if entries.values().any(|r| !r["skill"]["name"].is_string()) {
        return Err(io::Error::other("Invalid skill registry"));
    }
    Ok(entries)
}

pub(super) fn protected(s: &Value) -> bool {
    let scope = s["scope"].as_str().unwrap_or_default();
    ["system", "plugin", "app", "builtin", "admin", "managed"]
        .iter()
        .any(|v| scope.eq_ignore_ascii_case(v))
}

pub(super) fn updated(path: &Path) -> Option<u64> {
    let date = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Some(date.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

pub(super) fn valid(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    path.is_absolute()
        && !raw.contains('\0')
        && !raw
            .as_bytes()
            .iter()
            .take(2)
            .all(|c| matches!(c, b'/' | b'\\'))
        && !raw.split(['/', '\\']).any(|c| c == "..")
        && (!cfg!(windows)
            || !raw
                .get(2..)
                .unwrap_or_default()
                .split(['/', '\\'])
                .any(|c| c.contains(':') || c.ends_with(['.', ' '])))
}

pub(super) fn same(a: &Path, b: &Path) -> bool {
    a == b
        || (cfg!(windows)
            && a.components().count() == b.components().count()
            && a.components()
                .zip(b.components())
                .all(|(x, y)| x.as_os_str().eq_ignore_ascii_case(y.as_os_str())))
}

pub(super) fn real(path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    #[cfg(windows)]
    let canonical = {
        let text = canonical.to_str()?;
        let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
        PathBuf::from(plain)
    };
    valid(&canonical).then_some(canonical)
}

pub(super) fn roots(user: Option<&Path>, cwd: Option<&str>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = user {
        roots.extend(COMMON.iter().chain(HOME_ONLY).map(|p| home.join(p)));
    }
    if let Some(project) = cwd
        .map(Path::new)
        .filter(|p| valid(p) && p.parent().is_some())
    {
        let mut parents = vec![project];
        for dir in project.ancestors().take_while(|d| d.parent().is_some()) {
            if fs::symlink_metadata(dir.join(".git")).is_ok() {
                parents = project
                    .ancestors()
                    .take_while(|p| *p != dir)
                    .chain([dir])
                    .collect();
                break;
            }
            if user.is_some_and(|h| same(dir, h)) {
                break;
            }
        }
        for dir in parents {
            roots.extend(COMMON.iter().chain([&".agent/skills"]).map(|p| dir.join(p)));
        }
    }
    roots
}

pub(super) fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    m.is_symlink()
}

fn stat(path: &Path) -> Option<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Some(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

fn disabled(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".coop-disabled");
    s.into()
}

#[derive(PartialEq, Eq)]
pub(super) struct State {
    pub active: bool,
    pub disabled: bool,
    pub actual: PathBuf,
    pub from: PathBuf,
    pub to: PathBuf,
    pub(super) real_dir: PathBuf,
    document: Option<(u64, Option<SystemTime>, Option<SystemTime>)>,
}

pub(super) fn inspect(file: &Path, roots: &[PathBuf]) -> Option<State> {
    let name = file.file_name()?;
    let dir = file.parent()?;
    let root = dir.parent()?;
    if !valid(file)
        || !name.eq_ignore_ascii_case("skill.md")
        || dir.file_name()?.to_str()?.starts_with('.')
        || !roots.iter().any(|p| same(p, root))
    {
        return None;
    }
    let real_root = real(root)?;
    if !same(&real_root, root) {
        return None;
    }
    let a = stat(dir)?;
    let b = stat(&disabled(dir))?;
    let linked = a.as_ref().is_some_and(link) || b.as_ref().is_some_and(link);
    let target = if linked { dir } else { file };
    let off = disabled(target);
    let (a, b) = if linked {
        (a, b)
    } else {
        (stat(file)?, stat(&off)?)
    };
    if a.iter().chain(&b).any(|m| {
        if linked {
            !m.is_symlink()
        } else {
            !m.is_file() || link(m)
        }
    }) {
        return None;
    }
    let active = a.is_some();
    let disabled = b.is_some();
    let (from, to) = if active {
        (target.to_owned(), off)
    } else {
        (off, target.to_owned())
    };
    let real_dir = real(if linked { &from } else { dir })?;
    if !real_dir.starts_with(&real_root) || same(&real_dir, &real_root) {
        return None;
    }
    let actual = if linked {
        from.join(name)
    } else {
        from.clone()
    };
    let document = if active || disabled {
        let meta = fs::symlink_metadata(&actual).ok()?;
        if link(&meta) || !meta.is_file() || real(&actual)?.parent()? != real_dir {
            return None;
        }
        Some((meta.len(), meta.created().ok(), meta.modified().ok()))
    } else {
        None
    };
    Some(State {
        active,
        disabled,
        actual,
        from,
        to,
        real_dir,
        document,
    })
}
