use super::{DENIED, Failure, Outcome, Owner};
use crate::ws_rpc_shell_store::ShellStore;
use regex::Regex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const INVALID: Failure = Failure(
    "invalid_context",
    "Provide a readable UTF-8 file and valid lines within the project.",
);
const BLOCK: Failure = Failure(
    "blocked_secret",
    "Use a workspace-relative path without credentials.",
);

fn permitted(path: &str) -> Outcome<()> {
    let excluded = Regex::new(concat!(
        r"(?i)^(?:\.|con(?:\.|$)|prn(?:\.|$)|aux(?:\.|$)|nul(?:\.|$)|(?:com|lpt)[0-9](?:\.|$)|",
        r"id_(?:rsa|dsa|ecdsa|ed25519)(?:$|-)|(?:env|secrets?|credentials?)(?:\.|$)|node_modules$)",
        r"|\.(?:pem|key|p12|pfx|sqlite|db)(?:[.-]|$)"
    ))
    .map_err(|_| INVALID)?;
    if path.contains([':', '~', '\0'])
        || path
            .split(['/', '\\'])
            .any(|part| part.is_empty() || part.ends_with(['.', ' ']) || excluded.is_match(part))
    {
        return Err(BLOCK);
    }
    Ok(())
}

pub(super) async fn read(
    shell: Arc<ShellStore>,
    caller: Owner,
    refs: Vec<Value>,
) -> Outcome<Vec<Value>> {
    tokio::task::spawn_blocking(move || {
        let cwd: String = shell
            .sqlite()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT p.workspace_root FROM orchestration_v2_projection_threads t
             JOIN projection_projects p ON t.project_id=p.project_id
             WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
               AND p.deleted_at IS NULL AND p.archived_at IS NULL
               AND json_extract(t.payload_json,'$.worktreePath') IS NULL
               AND coalesce(t.provider_instance_id,t.default_provider)=?2
               AND EXISTS(SELECT 1 FROM orchestration_v2_projection_runs r
                 WHERE r.thread_id=t.thread_id AND r.completed_at IS NULL
                   AND coalesce(r.provider_instance_id,r.provider)=?2
                   AND r.status IN ('starting','running','waiting','preparing'))",
                    (&caller.thread, &caller.provider),
                    |row| row.get(0),
                )?)
            })
            .map_err(|_| DENIED)?;
        let path = Path::new(&cwd);
        if !path.is_absolute() || path.parent().is_none() {
            return Err(DENIED);
        }
        let root = path.canonicalize().map_err(|_| INVALID)?;
        let mut output = Vec::new();
        for reference in refs {
            if reference["kind"] != "file" {
                return Err(DENIED);
            }
            let relative = reference["path"].as_str().ok_or(INVALID)?;
            permitted(relative)?;
            let named = root.join(relative);
            if named.canonicalize().map_err(|_| INVALID)? != named {
                return Err(DENIED);
            }
            let file = crate::workspace_files::dispatch(
                "projects.readFile",
                &json!({"cwd":cwd,"relativePath":relative}),
                &cwd,
                shell.sqlite(),
            )
            .map_err(|_| INVALID)?;
            if file["truncated"] != false {
                return Err(INVALID);
            }
            let text = file["contents"].as_str().ok_or(INVALID)?;
            let excerpt = if let Some(lines) = reference.get("lines") {
                let start = lines["start"].as_u64().ok_or(INVALID)?;
                let end = lines["end"].as_u64().ok_or(INVALID)?;
                if start == 0 || end < start || end > 1_048_576 {
                    return Err(INVALID);
                }
                let slice = text
                    .split_inclusive('\n')
                    .skip(start as usize - 1)
                    .take((end - start + 1) as usize)
                    .collect::<String>();
                if slice.is_empty() {
                    return Err(INVALID);
                }
                slice
            } else {
                text.to_owned()
            };
            output.push(json!({"path":relative,"lines":reference["lines"],"text":excerpt}));
        }
        Ok(output)
    })
    .await
    .map_err(|_| INVALID)?
}

#[test]
fn excludes_secret_and_ambiguous_paths_before_opening() {
    for path in [
        ".env",
        "project/secrets.json",
        "x/../root",
        "NUL.txt",
        "output.db-wal",
        "/absolute",
        "C:\\code",
        "temp/host.pem",
        "node_modules/readme",
    ] {
        assert!(permitted(path).is_err());
    }
    assert!(permitted("src/main.rs").is_ok());
}
