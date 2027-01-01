//! Bypass cmd.exe only for known, forwarding-only package manager launchers.
//! Cache the template, never the Node executable or the caller's PATH.
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::SystemTime,
};

const MAX_SHIM: u64 = 32 * 1024;
const MAX_ENTRIES: usize = 128;

pub(super) struct Launch {
    pub exe: PathBuf,
    pub script: Option<PathBuf>,
    pub node_path: Option<OsString>,
}

#[derive(Clone)]
struct Template {
    target: PathBuf,
    node: bool,
    node_path: Option<OsString>,
}

struct Cached {
    modified: SystemTime,
    size: u64,
    template: Option<Template>,
}

fn cached(batch: &Path) -> Option<Template> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Cached>>> = LazyLock::new(Mutex::default);
    let file = File::open(batch).ok()?;
    let metadata = file.metadata().ok()?;
    let size = metadata.len();
    if !metadata.is_file() || size > MAX_SHIM {
        return None;
    }
    let modified = metadata.modified().ok()?;
    if let Some(entry) = CACHE.lock().get(batch)
        && entry.modified == modified
        && entry.size == size
    {
        return entry.template.clone();
    }
    let mut body = String::new();
    file.take(MAX_SHIM + 1).read_to_string(&mut body).ok()?;
    if body.len() as u64 != size {
        return None;
    }
    let template = parse(&body);
    let mut cache = CACHE.lock();
    if cache.len() >= MAX_ENTRIES {
        cache.clear();
    }
    cache.insert(
        batch.to_owned(),
        Cached {
            modified,
            size,
            template: template.clone(),
        },
    );
    template
}

pub(super) fn resolve(batch: &Path, path: Option<&OsStr>) -> Option<Launch> {
    if !batch.extension()?.eq_ignore_ascii_case("cmd") {
        return None;
    }
    let template = cached(batch)?;
    let dir = batch.parent()?;
    if template.target.starts_with("..") && !dir.file_name()?.eq_ignore_ascii_case(".bin") {
        return None;
    }
    let target = dir.join(template.target);
    if !target.is_file() {
        return None;
    }
    if !template.node {
        return Some(Launch {
            exe: target,
            script: None,
            node_path: None,
        });
    }
    let exe = std::iter::once(dir.to_path_buf())
        .chain(
            path.into_iter()
                .flat_map(std::env::split_paths)
                .filter(|p| p.is_absolute()),
        )
        .map(|dir| dir.join("node.exe"))
        .find(|p| p.is_file())?;
    Some(Launch {
        exe,
        script: Some(target),
        node_path: template.node_path,
    })
}

const NPM_HEADER: &[&str] = &[
    "@ECHO off",
    "GOTO start",
    ":find_dp0",
    "SET dp0=%~dp0",
    "EXIT /b",
    ":start",
    "SETLOCAL",
    "CALL :find_dp0",
];
const NPM_SELECT: &[&str] = &[
    r#"IF EXIST "%dp0%\node.exe" ("#,
    r#"  SET "_prog=%dp0%\node.exe""#,
    ") ELSE (",
    r#"  SET "_prog=node""#,
    "  SET PATHEXT=%PATHEXT:;.JS;=;%",
    ")",
];
const NPM_EXEC: &str = "endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & ";
const PATHEXT: &str = "SET PATHEXT=%PATHEXT:;.JS;=;%";

fn strip_lines<'a>(lines: &'a [&'a str], prefix: &[&str]) -> Option<&'a [&'a str]> {
    if lines
        .get(..prefix.len())?
        .iter()
        .zip(prefix)
        .all(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        Some(&lines[prefix.len()..])
    } else {
        None
    }
}

fn invocation<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let line = line.trim_start_matches([' ', '\t']);
    let command = line.strip_prefix('@').unwrap_or(line);
    if !command.get(..prefix.len())?.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let rest = &command[prefix.len()..];
    if !prefix.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let (arg, suffix) = rest
        .trim_start_matches([' ', '\t'])
        .strip_prefix('"')?
        .split_once('"')?;
    if !suffix.starts_with([' ', '\t']) || suffix.trim_start_matches([' ', '\t']) != "%*" {
        return None;
    }
    Some(arg)
}

fn parse(body: &str) -> Option<Template> {
    let lines: Vec<_> = body.lines().filter(|s| !s.is_empty()).collect();
    let mut node_path = None;
    let npm = strip_lines(&lines, NPM_HEADER);
    let (target, node) = if let Some(lines) = npm {
        let [line] = strip_lines(lines, NPM_SELECT).unwrap_or(lines) else {
            return None;
        };
        let run = line.strip_prefix(NPM_EXEC).unwrap_or(line);
        if let Some(script) = invocation(run, r#""%_prog%""#)
            .or_else(|| invocation(run, "%_prog%"))
            .or_else(|| invocation(run, "node"))
        {
            (script, true)
        } else {
            (invocation(line, "")?, false)
        }
    } else {
        let lines = strip_lines(&lines, &["@echo off"]).unwrap_or(&lines);
        let mut lines = strip_lines(lines, &["@SETLOCAL"]).unwrap_or(lines);
        // pnpm prepends literal module directories, retaining any existing NODE_PATH.
        if let [
            r"@IF NOT DEFINED NODE_PATH (",
            set,
            ") ELSE (",
            append,
            ")",
            rest @ ..,
        ] = lines
        {
            let value = set
                .trim_start()
                .strip_prefix(r#"@SET "NODE_PATH="#)?
                .strip_suffix('"')?;
            if value.contains(['%', '"', '!', '\r'])
                || value.is_empty()
                || append.trim_start() != format!(r#"@SET "NODE_PATH={value};%NODE_PATH%""#)
            {
                return None;
            }
            node_path = Some(value.into());
            lines = rest;
        }
        let lines = strip_lines(lines, &["@SET PATHEXT=%PATHEXT:;.JS;=;%"]).unwrap_or(lines);
        let script = match lines {
            [line] => invocation(line, "node")
                .or_else(|| invocation(line, "node.exe"))
                .or_else(|| invocation(line, r#""node""#))
                .or_else(|| invocation(line, r#""node.exe""#))
                .or_else(|| invocation(line, r#""%~dp0\node.exe""#))?,
            [check, local, ") ELSE (", ext, global, ")"]
            | [check, local, ") ELSE (", "  @SETLOCAL", ext, global, ")"]
                if check
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(r#"IF EXIST "%~dp0\node.exe" ("#)
                    && ext
                        .trim_start_matches([' ', '@'])
                        .eq_ignore_ascii_case(PATHEXT) =>
            {
                let script = invocation(local, r#""%~dp0\node.exe""#)?;
                if invocation(global, "node")? != script {
                    return None;
                }
                script
            }
            _ => return None,
        };
        (script, true)
    };
    let base = if npm.is_some() { "%dp0%" } else { "%~dp0" };
    let rest = target.strip_prefix(base)?;
    let raw = rest.strip_prefix(['\\', '/']).unwrap_or(rest);
    if raw.is_empty()
        || raw.contains(['%', '!', ':', '*', '?', '<', '>', '|'])
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    for (idx, part) in raw.split(['\\', '/']).enumerate() {
        if part == ".." && idx == 0 && node {
            continue;
        }
        if part.is_empty() || part.ends_with([' ', '.']) {
            return None;
        }
    }
    let target = PathBuf::from(raw);
    let valid = match target.extension().and_then(OsStr::to_str) {
        Some(ext) if node => ["js", "cjs", "mjs"]
            .iter()
            .any(|s| s.eq_ignore_ascii_case(ext)),
        Some(ext) => ext.eq_ignore_ascii_case("exe"),
        None => node,
    };
    valid.then_some(Template {
        target,
        node,
        node_path,
    })
}

#[cfg(test)]
mod tests;
