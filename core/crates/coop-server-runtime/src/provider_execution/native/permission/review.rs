//! Bound automatic grants to the workspace and verified, read-only skill resources.
use super::{
    acp, has_write_or_execution,
    paths::{Scope, local_path},
    read_only_request,
};
use acp::AcpPermissionDisposition::{self as Decision, Ask, Deny};
use coop_primitives::RuntimeMode;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Arguments {
    paths: Vec<(PathBuf, bool)>,
    target: bool,
    review: bool,
    execution: bool,
    skill_path: bool,
}

fn external(value: &str) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|part| {
            part.eq_ignore_ascii_case("mcp")
                || part
                    .get(..4)
                    .is_some_and(|s| s.eq_ignore_ascii_case("mcp_"))
        })
}

impl Arguments {
    fn path(&mut self, value: &Value, key: &str) -> Option<()> {
        if self.paths.len() >= 64 {
            return None;
        }
        let cwd = matches!(key, "cwd" | "workingdirectory" | "workingdir");
        self.skill_path |= matches!(key, "skillpath" | "skillpaths");
        self.target |= !cwd;
        self.paths.push((local_path(value.as_str()?)?, cwd));
        Some(())
    }

    fn scan(&mut self, value: &Value, depth: usize) -> Option<()> {
        if depth > 16 {
            return None;
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    self.scan(item, depth + 1)?;
                }
            }
            Value::Object(fields) => {
                for (key, value) in fields {
                    let key = key.to_ascii_lowercase().replace(['_', '-'], "");
                    match key.as_str() {
                        "requiresreview" => self.review |= value != false,
                        "locations" | "content" if depth == 1 => {
                            for item in value.as_array().filter(|items| items.len() <= 64)? {
                                if (key == "locations" || item["type"] == "diff")
                                    && !item
                                        .as_object()?
                                        .keys()
                                        .any(|k| k.eq_ignore_ascii_case("path"))
                                {
                                    return None;
                                }
                            }
                        }
                        "cwd" | "workingdirectory" | "workingdir" | "file" | "filename"
                        | "target" | "targetfile" | "source" | "destination" | "directory"
                        | "dir" => self.path(value, &key)?,
                        k if k.ends_with("uri") || k.ends_with("url") || k.starts_with("mcp") => {
                            return None;
                        }
                        k if k.ends_with("path") || k.ends_with("filename") => {
                            self.path(value, &key)?
                        }
                        "uris" | "urls" => return None,
                        "files" | "directories" | "filenames" => {
                            for item in value.as_array()? {
                                self.path(item, &key)?;
                            }
                        }
                        k if k.ends_with("paths") => {
                            for item in value.as_array()? {
                                self.path(item, &key)?;
                            }
                        }
                        "command" | "cmd" | "args" | "argv" | "script" | "shell"
                        | "commandline" | "exec" | "execute" | "terminal" => self.execution = true,
                        "title" | "name" | "toolname" | "tool" | "kind" | "server" | "type"
                            if value.as_str().is_some_and(external) =>
                        {
                            return None;
                        }
                        _ => {}
                    }
                    self.scan(value, depth + 1)?;
                }
            }
            _ => {}
        }
        Some(())
    }
}

pub(super) struct Profile<'a> {
    pub driver: &'a str,
    pub home: Option<&'a Path>,
    pub user: Option<PathBuf>,
}

pub(super) async fn decide(
    mode: RuntimeMode,
    read_only: bool,
    cwd: &str,
    profile: Profile<'_>,
    params: &Value,
) -> Decision {
    let tool = &params["toolCall"];
    let input = &tool["rawInput"];
    let kind = tool["kind"].as_str();
    let activation = acp::policy::is_skill_activation(tool);
    let read = read_only_request(tool);
    let mut args = Arguments::default();
    let explicit = [params, tool, &params["_meta"], &tool["_meta"]]
        .iter()
        .any(|v| v.get("requiresReview").is_some_and(|flag| flag != false));
    if mode == RuntimeMode::FullAccess && !read_only {
        return acp::evaluate_permission_policy(false, mode, kind, explicit);
    }
    if args.scan(params, 0).is_none() || (!input.is_null() && !input.is_object()) {
        return Deny;
    }
    let reader = acp::policy::is_skill_reader(tool);
    let skill_only = activation || args.skill_path || (reader && kind != Some("read"));
    let pure = read || (skill_only && (reader || activation) && !has_write_or_execution(tool, 0));
    if ((read_only || kind.is_some_and(acp::is_acp_read_kind) || skill_only)
        && (!pure || args.execution || has_write_or_execution(&params["_meta"], 1)))
        || (skill_only && !args.target)
    {
        return Deny;
    }
    let can_read_skill = pure && (reader || activation);
    if skill_only && !can_read_skill {
        return Deny;
    }
    let review = explicit || args.review || mode == RuntimeMode::ApprovalRequired;
    if !args.paths.is_empty() {
        let driver = profile.driver.to_owned();
        let Some(cwd) = local_path(cwd).filter(|p| p.is_absolute()) else {
            return Deny;
        };
        let home = profile
            .home
            .and_then(Path::to_str)
            .and_then(local_path)
            .filter(|p| p.is_absolute());
        // An invalid configured home cannot fall back to the default profile.
        let valid_profile = profile.home.is_none() || home.is_some();
        let paths = args.paths;
        let valid = tokio::task::spawn_blocking(move || {
            let roots = if can_read_skill
                && valid_profile
                && (skill_only
                    || paths
                        .iter()
                        .any(|(p, _)| p.is_absolute() && !p.starts_with(&cwd)))
            {
                let mut roots: Vec<_> = crate::skill_roots::plain_collections(
                    &driver,
                    home.as_deref(),
                    profile.user.as_deref(),
                    Some(&cwd),
                )
                .into_iter()
                .map(|c| (c.path.clone(), c.path))
                .collect();
                for (link, target) in crate::skill_roots::mounts(&driver, home.as_deref()) {
                    roots.push((target.clone(), target.clone()));
                    roots.push((link, target));
                }
                roots
            } else {
                Vec::new()
            };
            let Some(scope) = Scope::new(cwd, roots) else {
                return false;
            };
            paths.iter().all(|(path, is_cwd)| {
                scope.contains(path, skill_only && !is_cwd, can_read_skill && !is_cwd)
            })
        })
        .await
        .unwrap_or(false);
        if !valid {
            return if read_only || skill_only || read {
                Deny
            } else {
                Ask
            };
        }
    }
    let checked_kind = match kind {
        _ if skill_only => "read",
        Some("read" | "search" | "think") if read => "read",
        Some("edit") if args.target && !args.execution => "edit",
        Some("execute")
            if mode == RuntimeMode::Auto
                && ["command", "cmd", "argv"].iter().any(|key| {
                    let value = &input[key];
                    value.as_str().is_some_and(|s| !s.trim().is_empty())
                        || value
                            .as_array()
                            .is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_string))
                }) =>
        {
            "execute"
        }
        _ => return Ask,
    };
    acp::evaluate_permission_policy(read_only, mode, Some(checked_kind), review)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    async fn required(mode: RuntimeMode, cwd: &str, params: &Value) -> bool {
        decide(
            mode,
            false,
            cwd,
            Profile {
                driver: "kiro",
                home: None,
                user: None,
            },
            params,
        )
        .await
            != Decision::Allow
    }
    #[tokio::test]
    async fn automatic_grants_require_owned_paths_and_consistent_arguments() -> std::io::Result<()>
    {
        let cwd = std::env::current_dir()?;
        let cwd = &cwd.to_string_lossy();
        let edit = json!({"toolCall":{"kind":"edit","rawInput":{"file_path":"src/lib.rs"}}});
        assert!(!required(RuntimeMode::AutoAcceptEdits, cwd, &edit).await);
        assert!(required(RuntimeMode::ApprovalRequired, cwd, &edit).await);
        for tool in [
            json!({"kind":"edit"}),
            json!({"kind":"edit","rawInput":{"path":"../outside"}}),
            json!({"kind":"edit","rawInput":{"path":"safe","command":"echo"}}),
            json!({"kind":"edit","locations":[{"path":"safe"},{"path":"../escape"}]}),
            json!({"kind":"read","requiresReview":true}),
        ] {
            assert!(required(RuntimeMode::Auto, cwd, &json!({"toolCall":tool})).await);
        }
        let execute = json!({"toolCall":{"kind":"execute","rawInput":{"command":"cargo test"}}});
        assert!(!required(RuntimeMode::Auto, cwd, &execute).await);
        assert!(required(RuntimeMode::AutoAcceptEdits, cwd, &execute).await);
        Ok(())
    }
}
