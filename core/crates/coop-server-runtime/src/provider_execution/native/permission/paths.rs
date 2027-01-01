//! Validate lexical paths before touching the filesystem, then check real locations.
use std::path::{Path, PathBuf};

fn sensitive(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with(".env")
        || name.contains("credential")
        || matches!(
            name.as_str(),
            ".ssh"
                | ".aws"
                | ".gnupg"
                | ".netrc"
                | ".npmrc"
                | ".git-credentials"
                | "auth.json"
                | "tokens.json"
                | "token.json"
                | "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "secrets"
                | "secrets.json"
        )
        || name.ends_with(".pem")
        || name.ends_with(".key")
}

pub(super) fn local_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.len() > 4096 || raw.trim() != raw || raw.contains(char::is_control) {
        return None;
    }
    #[cfg(windows)]
    let normalized = raw.replace('/', "\\");
    #[cfg(windows)]
    let (raw, tail) = {
        let ordinary = normalized.strip_prefix(r"\\?\").unwrap_or(&normalized);
        let drive = matches!(ordinary.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic());
        if !drive && (ordinary.starts_with('\\') || ordinary != normalized) {
            return None;
        }
        (ordinary, if drive { &ordinary[3..] } else { ordinary })
    };
    #[cfg(not(windows))]
    let tail = raw;
    if tail.contains([':', '*', '?'])
        || (!cfg!(windows) && tail.contains('\\'))
        || tail.split(['/', '\\']).any(|part| {
            part != "."
                && (part.ends_with([' ', '.'])
                    || part.starts_with(['~', '$', '%'])
                    || sensitive(part))
        })
    {
        return None;
    }
    Some(PathBuf::from(raw))
}

// Compare whole components. Windows canonicalize returns a verbatim disk path.
fn below(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let ordinary = |p: &Path| {
            p.to_str()
                .map(|s| PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(s)))
        };
        let (Some(path), Some(base)) = (ordinary(path), ordinary(base)) else {
            return false;
        };
        let mut parts = path.components();
        base.components().all(|b| {
            parts
                .next()
                .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
        })
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

fn clean_real(path: &Path) -> bool {
    path.to_str().and_then(local_path).is_some()
}

pub(super) struct Scope {
    cwd: PathBuf,
    real: PathBuf,
    roots: Vec<(PathBuf, PathBuf)>,
}

impl Scope {
    pub(super) fn new(cwd: PathBuf, roots: Vec<(PathBuf, PathBuf)>) -> Option<Self> {
        let real = cwd.canonicalize().ok()?;
        real.is_dir().then_some(Self { cwd, real, roots })
    }

    pub(super) fn contains(&self, path: &Path, skill_only: bool, can_read_skill: bool) -> bool {
        let mut candidate = self.cwd.join(path);
        let workspace = below(&candidate, &self.cwd) || below(&candidate, &self.real);
        if !skill_only && workspace {
            // New workspace files inherit the scope of their nearest existing ancestor.
            loop {
                match candidate.symlink_metadata() {
                    Ok(_) => {
                        return candidate
                            .canonicalize()
                            .is_ok_and(|actual| clean_real(&actual) && below(&actual, &self.real));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound && candidate.pop() => {}
                    Err(_) => return false,
                }
            }
        }
        can_read_skill
            && self.roots.iter().any(|(root, target)| {
                if !below(&candidate, root) {
                    return false;
                }
                // Only the verified mount prefix may change. Every descendant
                // must resolve to the identical relative path in the snapshot.
                let suffix: PathBuf = candidate
                    .components()
                    .skip(root.components().count())
                    .collect();
                let expected = target.join(suffix);
                let (Ok(real_root), Ok(actual)) = (root.canonicalize(), candidate.canonicalize())
                else {
                    return false;
                };
                // Reject aliases into a different skill as well as junctions out of the collection.
                if !below(&real_root, target)
                    || !below(target, &real_root)
                    || !below(&actual, &real_root)
                    || !below(&actual, &expected)
                    || !below(&expected, &actual)
                    || !clean_real(&actual)
                    || !(actual.is_file() || actual.is_dir())
                {
                    return false;
                }
                actual
                    .ancestors()
                    .take_while(|dir| dir.components().count() > real_root.components().count())
                    .any(|dir| {
                        let manifest = dir.join("SKILL.md");
                        manifest
                            .symlink_metadata()
                            .is_ok_and(|m| m.is_file() && m.len() > 0)
                            && matches!(dir.join("SKILL.md.coop-disabled").symlink_metadata(),
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                            && manifest.canonicalize().is_ok_and(|file| below(&file, dir))
                    })
            })
    }
}
