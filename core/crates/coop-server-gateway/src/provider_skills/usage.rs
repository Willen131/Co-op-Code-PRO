//! Attribute one aggregate to at most one catalog entry. Usage paths come
//! from tool input, so only resolve filesystem aliases on the catalog side.
use super::{Value, paths};
use std::{collections::HashMap, path::Path};

type Unique = HashMap<String, Option<usize>>;

fn insert(map: &mut Unique, key: String, index: usize) {
    map.entry(key)
        .and_modify(|slot| {
            if *slot != Some(index) {
                *slot = None;
            }
        })
        .or_insert(Some(index));
}

fn key(raw: &str) -> String {
    let raw = raw.trim().trim_matches(['"', '\'']);
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    let raw = paths::path_key(paths::logical_path(raw)).replace('\\', "/");
    let Some((dir, doc)) = raw.rsplit_once('/') else {
        return raw;
    };
    if !doc.eq_ignore_ascii_case("skill.md") {
        return raw;
    }
    let dir = dir.strip_suffix(".coop-disabled").unwrap_or(dir);
    format!("{dir}/SKILL.md")
}

fn split(path: &str) -> Option<(&str, &str)> {
    let dir = path.strip_suffix("/SKILL.md")?;
    dir.rsplit_once('/')
}

// Keep mirror roles separate. In particular, .agents and .codex can each
// define the same folder, as can a project and the selected user profile.
fn mirror(path: &str) -> Option<String> {
    let (root, name) = split(path)?;
    let kind = if root.ends_with("/.coop-managed-skills/codex")
        || root.ends_with("/shadow/skills")
        || root.contains("/codex-shadow/") && root.ends_with("/skills")
    {
        "codex"
    } else if root.ends_with("/.coop-managed-skills/agents")
        || root.ends_with("/plugins/coop-user-agents-skills/skills")
    {
        "agents"
    } else if root.ends_with("/.coop-managed-skills/gemini") || root.ends_with("/config/skills") {
        "gemini"
    } else if root.ends_with("/.coop-managed-skills/cli")
        || root.ends_with("/antigravity-cli/skills")
    {
        "cli"
    } else if root.ends_with("/builtin/skills") {
        "builtin"
    } else {
        return None;
    };
    Some(format!("{kind}/{name}"))
}

#[derive(Default)]
pub(super) struct Index {
    paths: HashMap<String, usize>,
    aliases: Unique,
    names: Unique,
}

impl Index {
    pub(super) fn new(rows: &[Value]) -> Self {
        let mut index = Self::default();
        for (i, row) in rows.iter().enumerate() {
            if let Some(raw) = row["path"].as_str() {
                index.paths.insert(key(raw), i);
            }
        }
        for (i, row) in rows.iter().enumerate() {
            let Some(raw) = row["path"].as_str() else {
                continue;
            };
            let path = key(raw);
            let owner = if row["canReveal"] == true
                && let Some(real) = paths::real(Path::new(raw))
            {
                let real = key(&real.to_string_lossy());
                let owner = index.paths.get(&real).copied().unwrap_or(i);
                index.paths.insert(path.clone(), owner);
                insert(&mut index.aliases, real, owner);
                owner
            } else {
                i
            };
            if let Some(name) = row["name"].as_str() {
                insert(&mut index.names, name.trim().to_lowercase(), owner);
            }
            if let Some((root, name)) = split(&path) {
                let role = match row["scope"].as_str() {
                    Some("user") if root.ends_with("/.agents/skills") => "agents",
                    Some("user") if root.ends_with("/config/skills") => "gemini",
                    Some("user") if root.ends_with("/antigravity-cli/skills") => "cli",
                    Some("user") => "codex",
                    Some("builtin") => "builtin",
                    _ => continue,
                };
                insert(&mut index.aliases, format!("{role}/{name}"), owner);
            }
        }
        index
    }

    fn lookup(&self, path: Option<&str>, skill_key: &str) -> Option<usize> {
        if let Some(path) = path {
            let path = key(path);
            if let Some(i) = self.paths.get(&path) {
                return Some(*i);
            }
            if let Some(i) = self.aliases.get(&path) {
                return *i;
            }
            if let Some(alias) = mirror(&path)
                && let Some(i) = self.aliases.get(&alias)
            {
                return *i;
            }
        }
        self.names
            .get(&skill_key.trim().to_lowercase())
            .copied()
            .flatten()
    }

    pub(super) fn merge(
        &self,
        conn: &rusqlite::Connection,
        instance: &str,
        rows: &mut [Value],
    ) -> rusqlite::Result<()> {
        let mut query = conn.prepare_cached(include_str!("../provider_skill_usage.sql"))?;
        let mut stats = query.query([instance])?;
        let mut totals = vec![(0_u64, None::<String>); rows.len()];
        while let Some(stat) = stats.next()? {
            let key: String = stat.get(0)?;
            let path: Option<String> = stat.get(1)?;
            if let Some(i) = self.lookup(path.as_deref(), &key) {
                let (count, latest) = &mut totals[i];
                *count = count.saturating_add(stat.get(2)?);
                let last: String = stat.get(3)?;
                if latest.as_ref().is_none_or(|s| s < &last) {
                    *latest = Some(last);
                }
            }
        }
        for (row, (count, last)) in rows.iter_mut().zip(totals) {
            row["usageCount"] = count.into();
            row["lastUsedAt"] = last.into();
        }
        Ok(())
    }
}
