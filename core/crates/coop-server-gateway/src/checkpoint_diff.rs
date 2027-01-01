//! Resolve turn and thread diffs from persisted checkpoint metadata.
//! No caller-supplied Git path, revision, or fallback to HEAD.

mod git;
mod patch;
#[cfg(test)]
mod tests;
mod workspace;

use crate::GatewayError;
use coop_server_runtime::ProviderExecution;
use coop_sqlite::SqliteKernel;
use coop_vcs::checkpoint_ref_for_scope;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::PathBuf;

type RpcResult<T> = Result<T, GatewayError>;

fn unavailable(reason: &str) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}
fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid checkpoint diff request or turn range".into(),
    }
}

pub fn dispatch(method: &str, payload: &Value, sqlite: &SqliteKernel) -> RpcResult<Value> {
    let count = |key: &str| {
        payload[key]
            .as_u64()
            .filter(|v| *v <= 9_007_199_254_740_991)
            .ok_or_else(invalid)
    };
    let from = match method {
        "orchestration.getFullThreadDiff" => 0,
        "orchestration.getTurnDiff" => count("fromTurnCount")?,
        _ => {
            return Err(GatewayError::UnknownMethod {
                method: method.into(),
            });
        }
    };
    let to = count("toTurnCount")?;
    let thread = payload["threadId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s)
        .ok_or_else(invalid)?;
    let ignore = match payload.get("ignoreWhitespace") {
        None => true,
        Some(value) => value.as_bool().ok_or_else(invalid)?,
    };
    if from > to {
        return Err(invalid());
    }
    let diff = if from == to {
        String::new()
    } else {
        let ctx = context(sqlite, thread, from, to)?;
        git::compare(ctx, ignore)?
    };
    Ok(json!({"threadId":thread,"fromTurnCount":from,"toTurnCount":to,"diff":diff}))
}

struct Context {
    project: PathBuf,
    worktree: Option<PathBuf>,
    cwd: PathBuf,
    from: String,
    to: String,
}

struct Checkpoint {
    scope: String,
    ordinal: u64,
    reference: String,
    cwd: PathBuf,
}

impl Checkpoint {
    fn verified_ref(self) -> RpcResult<String> {
        if self.reference != checkpoint_ref_for_scope(&self.scope, self.ordinal) {
            return Err(unavailable("Checkpoint reference does not match its scope"));
        }
        Ok(self.reference)
    }
}

fn checkpoint(
    db: &rusqlite::Connection,
    thread: &str,
    count: u64,
) -> rusqlite::Result<Option<Checkpoint>> {
    db.query_row(
        "SELECT c.scope_id,c.ordinal_within_scope,json_extract(c.payload_json,'$.ref'),
                json_extract(s.payload_json,'$.cwd')
         FROM orchestration_v2_projection_checkpoints c
         JOIN orchestration_v2_projection_checkpoint_scopes s
           ON s.thread_id=c.thread_id AND s.scope_id=c.scope_id
         JOIN orchestration_v2_projection_runs r
           ON r.thread_id=c.thread_id AND r.run_id=c.run_id
         WHERE c.thread_id=?1 AND c.status='ready' AND c.app_run_ordinal=?2
           AND (r.status='completed' OR (r.status='failed' AND r.run_id GLOB 'direct-run:*'))
         ORDER BY c.scope_id, c.ordinal_within_scope LIMIT 1",
        (thread, count),
        |row| {
            Ok(Checkpoint {
                scope: row.get(0)?,
                ordinal: row.get(1)?,
                reference: row.get(2)?,
                cwd: PathBuf::from(row.get::<_, String>(3)?),
            })
        },
    )
    .optional()
}

fn context(sqlite: &SqliteKernel, thread: &str, from: u64, to: u64) -> RpcResult<Context> {
    let (workspace, end, start, baseline) = sqlite
        .read(|db| {
            let workspace = db
                .query_row(
                    "SELECT p.workspace_root,json_extract(t.payload_json,'$.worktreePath')
                 FROM orchestration_v2_projection_threads t
                 JOIN projection_projects p ON p.project_id=t.project_id
                 WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
                    [thread],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            let end = checkpoint(db, thread, to)?;
            let (start, baseline) = if from == 0 {
                let scope = db
                    .query_row(
                        "SELECT scope_id FROM orchestration_v2_projection_checkpoint_scopes
                     WHERE thread_id=?1 AND kind='root_run'
                     ORDER BY ordinal_within_parent,scope_id LIMIT 1",
                        [thread],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?;
                (None, scope.map(|s| checkpoint_ref_for_scope(&s, 0)))
            } else if let Some(target) = end.as_ref().filter(|_| from + 1 == to) {
                // Adjacent counts request one turn. Its scope may skip app runs.
                let previous = ProviderExecution::previous_ready_checkpoint(
                    db,
                    thread,
                    &target.scope,
                    target.ordinal,
                )?;
                (None, previous.map(|(_, reference)| reference))
            } else {
                (checkpoint(db, thread, from)?, None)
            };
            Ok((workspace, end, start, baseline))
        })
        .map_err(|_| unavailable("Cannot read checkpoint metadata"))?;
    let (project, worktree) = workspace.ok_or_else(|| GatewayError::NotFound {
        reason: "Thread workspace unavailable".into(),
    })?;
    let end =
        end.ok_or_else(|| unavailable("No ready checkpoint for the requested completed turn"))?;
    let from = match (baseline, start) {
        (Some(reference), _) => reference,
        (_, Some(cp)) => cp.verified_ref()?,
        _ => return Err(unavailable("Starting checkpoint unavailable")),
    };
    Ok(Context {
        project: project.into(),
        worktree: worktree.map(Into::into),
        cwd: end.cwd.clone(),
        from,
        to: end.verified_ref()?,
    })
}
