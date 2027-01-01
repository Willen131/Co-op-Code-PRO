//! Skill collections for one provider profile and one workspace.
mod profile;
pub(crate) use profile::program_home;
pub use profile::{InstanceProfile, instance_profile};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn roots(
    driver: &str,
    instance_home: Option<&Path>,
    user_home: Option<&Path>,
    cwd: Option<&Path>,
) -> Vec<PathBuf> {
    collections(driver, instance_home, user_home, cwd)
        .into_iter()
        .map(|root| root.path)
        .collect()
}

#[derive(Debug)]
pub struct Collection {
    pub path: PathBuf,
    pub scope: &'static str,
    pub namespace: Option<String>,
}

fn local(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().is_some()
        && path.to_str().is_some_and(|raw| {
            !raw.starts_with(r"\\")
                && !raw.starts_with("//")
                && !raw.contains('\0')
                && !raw.split(['/', '\\']).any(|s| s == "..")
                && (!cfg!(windows)
                    || !raw[2..]
                        .split(['/', '\\'])
                        .any(|s| s.contains(':') || s.ends_with(['.', ' '])))
        })
}

// Reject junctions and symlinked ancestors too. A selected root must not
// silently turn a target outside the profile into a new trusted collection.
pub fn plain_directory(path: &Path) -> bool {
    if !local(path) {
        return false;
    }
    let Ok(actual) = fs::canonicalize(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        let Some(raw) = actual.to_str() else {
            return false;
        };
        let actual = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
        actual.components().count() == path.components().count()
            && actual
                .components()
                .zip(path.components())
                .all(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
            && actual.is_dir()
    }
    #[cfg(not(windows))]
    {
        actual == path && actual.is_dir()
    }
}

#[derive(Default)]
struct Builder {
    items: Vec<Collection>,
    remaining: usize,
}

impl Builder {
    fn add(&mut self, path: PathBuf, scope: &'static str, namespace: Option<String>) {
        if !self.items.iter().any(|c| c.path == path) && plain_directory(&path) {
            self.items.push(Collection {
                path,
                scope,
                namespace,
            });
        }
    }

    fn plugins(&mut self, base: &Path, depth: usize, claude: bool) {
        if self.remaining == 0 || !plain_directory(base) {
            return;
        }
        let Ok(entries) = fs::read_dir(base) else {
            return;
        };
        for result in entries {
            if self.remaining == 0 {
                break;
            }
            self.remaining -= 1;
            let Ok(entry) = result else { continue };
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.')
                || name.trim().is_empty()
                || name.eq_ignore_ascii_case("node_modules")
                || !entry.file_type().is_ok_and(|t| t.is_dir())
                || !plain_directory(&entry.path())
            {
                continue;
            }
            if depth > 1 {
                self.plugins(&entry.path(), depth - 1, claude);
                continue;
            }
            let skills = entry.path().join("skills");
            if plain_directory(&skills) {
                let plugin = if claude
                    && base
                        .parent()
                        .and_then(Path::parent)
                        .is_some_and(|p| p.ends_with("plugins/cache"))
                {
                    base.file_name().and_then(|s| s.to_str()).map(str::to_owned)
                } else {
                    claude.then_some(name)
                };
                self.add(skills, "plugin", plugin);
            }
        }
    }
}

pub(crate) fn mounts(driver: &str, instance_home: Option<&Path>) -> Vec<(PathBuf, PathBuf)> {
    use coop_sandbox::ManagedSkills;
    let Some(home) = instance_home.filter(|p| local(p)) else {
        return Vec::new();
    };
    let managed = match driver {
        "antigravity" => ManagedSkills::Antigravity,
        "codex" => ManagedSkills::Codex,
        _ => return Vec::new(),
    };
    managed.snapshot_roots(home).unwrap_or_default()
}

pub fn collections(
    driver: &str,
    instance_home: Option<&Path>,
    user_home: Option<&Path>,
    cwd: Option<&Path>,
) -> Vec<Collection> {
    let mut items = plain_collections(driver, instance_home, user_home, cwd);
    for (_, path) in mounts(driver, instance_home) {
        if plain_directory(&path) {
            // Gateway treats plugin collections as read-only.
            items.push(Collection {
                path,
                scope: "plugin",
                namespace: None,
            });
        }
    }
    items
}

/// Explicit homes replace all user defaults. Project search stops at the
/// nearest repository boundary, and never walks above the user home.
pub fn plain_collections(
    driver: &str,
    instance_home: Option<&Path>,
    user_home: Option<&Path>,
    cwd: Option<&Path>,
) -> Vec<Collection> {
    let (default, project): (&str, &[&str]) = match driver {
        "codex" => (".codex", &[".codex", ".agents"]),
        "claudeAgent" => (".claude", &[".claude"]),
        "cursor" => (".cursor", &[".cursor", ".agents"]),
        "grok" => (".grok", &[".grok", ".agents"]),
        "fx" => (".fx", &[".fx", ".agents"]),
        "opencode" => (".config/opencode", &[".opencode", ".agents", ".claude"]),
        "antigravity" => (".gemini", &[".gemini", ".agents", ".agent"]),
        "kiro" => (".kiro", &[".kiro", ".agents"]),
        "pi" => (".pi/agent", &[".pi", ".agents"]),
        "muse" => (".muse", &[".muse", ".agents"]),
        "acpRegistry" => (".agents", &[".agents"]),
        _ => return Vec::new(),
    };
    let mut b = Builder {
        remaining: 2048,
        ..Builder::default()
    };
    let user = user_home.filter(|p| local(p));
    let home = instance_home
        .map(Path::to_owned)
        .or_else(|| user.map(|p| p.join(default)));
    if let Some(home) = home.filter(|p| local(p)) {
        if driver == "antigravity" {
            for sub in ["config/skills", "antigravity-cli/skills"] {
                b.add(home.join(sub), "user", None);
            }
            for sub in [
                "builtin/skills",
                "config/builtin/skills",
                "antigravity-cli/builtin/skills",
            ] {
                b.add(home.join(sub), "builtin", None);
            }
            b.plugins(&home.join("config/plugins"), 1, false);
            b.plugins(&home.join("plugins"), 1, false);
        } else {
            b.add(home.join("skills"), "user", None);
        }
        if instance_home.is_none()
            && let Some(user) = user
        {
            if project.contains(&".agents") && driver != "antigravity" {
                b.add(user.join(".agents/skills"), "user", None);
            }
            if driver == "opencode" {
                b.add(user.join(".opencode/skills"), "user", None);
                b.add(user.join(".claude/skills"), "user", None);
            }
        }
        if driver == "cursor" {
            b.add(home.join("skills-cursor"), "builtin", None);
        }
        if driver == "acpRegistry" && instance_home.is_some() {
            b.add(home.join(".agents/skills"), "user", None);
        }
        if matches!(driver, "codex" | "cursor" | "claudeAgent") {
            b.plugins(&home.join("plugins"), 1, driver == "claudeAgent");
            let cache = home.join("plugins/cache");
            b.plugins(&cache, 1, driver == "claudeAgent");
            if driver == "cursor" {
                b.plugins(&cache, 2, false);
            }
            b.plugins(&cache, 3, driver == "claudeAgent");
        }
    }
    if let Some(cwd) = cwd.filter(|p| local(p)) {
        let boundary = cwd
            .ancestors()
            .take_while(|p| p.parent().is_some() && Some(*p) != user)
            .find(|p| p.join(".git").exists())
            .unwrap_or(cwd);
        for base in cwd.ancestors() {
            for sub in project {
                let folder = base.join(sub);
                b.add(folder.join("skills"), "project", None);
                if matches!(driver, "codex" | "cursor" | "claudeAgent" | "antigravity") {
                    b.plugins(&folder.join("plugins"), 1, driver == "claudeAgent");
                }
                if driver == "codex" {
                    b.plugins(&folder.join("skills/plugins"), 1, false);
                }
            }
            if matches!(driver, "codex" | "antigravity") {
                b.plugins(&base.join("plugins"), 1, false);
            }
            if base == boundary {
                break;
            }
        }
    }
    b.items
}

#[cfg(test)]
mod tests;
