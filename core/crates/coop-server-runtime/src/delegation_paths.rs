//! Relative delegation paths used by both briefing and transactional admission.
use std::io::ErrorKind;
use std::path::Path;

const INVALID: &str = "Invalid relative workspace path.";
const OUTSIDE: &str = "allowedPaths must resolve inside the workspace.";

pub fn relative(raw: &str) -> Result<String, &'static str> {
    let path = raw.replace('\\', "/");
    if path.starts_with('/') || path.contains([':', '*', '?']) || path.chars().any(char::is_control)
    {
        return Err(INVALID);
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if matches!(part, "" | ".") {
            continue;
        }
        if part == ".." || part.trim() != part || part.ends_with('.') {
            return Err(INVALID);
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return Err(INVALID);
    }
    Ok(parts.join("/"))
}

/// Resolve each existing component before accepting a missing suffix. A dangling
/// link exists according to symlink_metadata, so it cannot masquerade as a new file.
pub fn resolve(real_root: &Path, raw: &str) -> Result<String, &'static str> {
    let lexical = relative(raw)?;
    let mut target = real_root.to_owned();
    let mut parts = lexical.split('/').peekable();
    while let Some(part) = parts.next() {
        target.push(part);
        match target.symlink_metadata() {
            Ok(_) => {
                target = target.canonicalize().map_err(|_| OUTSIDE)?;
                if !target.starts_with(real_root) || (parts.peek().is_some() && !target.is_dir()) {
                    return Err(OUTSIDE);
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                target.extend(parts);
                break;
            }
            Err(_) => return Err(OUTSIDE),
        }
    }
    resolved_relative(real_root, &target)
}

pub fn resolved_relative(real_root: &Path, target: &Path) -> Result<String, &'static str> {
    let resolved = target
        .strip_prefix(real_root)
        .map_err(|_| OUTSIDE)?
        .to_str()
        .ok_or(INVALID)?;
    #[cfg(not(windows))]
    if resolved.contains('\\') {
        return Err(INVALID);
    }
    relative(resolved)
}

pub fn comparison_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

pub fn contains(directory: &str, candidate: &str) -> bool {
    candidate == directory
        || candidate
            .strip_prefix(directory)
            .is_some_and(|tail| tail.starts_with('/'))
}
