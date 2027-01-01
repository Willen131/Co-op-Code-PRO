//! Direct workspace file editing (write, patch, move, delete) with batch pre-validation and rollback.
//! All paths checked by workspace_access::edit_path

use super::*;
#[path = "edit_cards.rs"]
mod edit_cards;
#[path = "edit_transaction.rs"]
mod edit_transaction;
use crate::mobile_files_fs::is_reparse_or_symlink;
use coop_primitives::RuntimeMode;
use edit_cards::{build_move_card, build_text_card};
use edit_transaction::EditTransaction;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{self, Read};
use std::{fs, path::Path};
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::{Instant, timeout_at};

const MAX_OPS: usize = 20;
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_READ_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BACKUP_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PROMPT_BYTES: usize = 4 * 1024;

pub(super) fn tools() -> Vec<Tool> {
    let (s, id) = (
        json!({"type":"string"}),
        json!({"type":"string","minLength":1}),
    );
    let nonneg = json!({"type":"integer","minimum":0});
    let patch = json!({"type":"object","additionalProperties":false,"required":["oldText","newText"],
        "properties":{"oldText":&s,"newText":&s,"replaceAll":{"type":"boolean"}}});
    let op = json!({"type":"object","additionalProperties":false,"required":["op","path"],
        "properties":{"op":{"type":"string","enum":["write","patch","move","delete"]},
            "path":&id,"content":&s,"to":&id,"oldText":&s,"newText":&s,
            "replaceAll":{"type":"boolean"},"patches":{"type":"array","minItems":1,"items":patch}}});
    let verify = json!({"type":"object","additionalProperties":false,"required":["command"],
        "properties":{"command":&id,"args":{"type":"array","items":&s},"cwd":&s,"waitMs":&nonneg}});
    vec![Tool {
        name: "coop_direct_edit",
        description: "Atomic edits. autoCheckpoint saves before edits. Approval, locks and verify share waitMs.",
        write: true,
        schema: json!({"type":"object","additionalProperties":false,"required":["threadId","operations"],
            "properties":{"threadId":&id,"operations":{"type":"array","minItems":1,"maxItems":20,"items":op},
                "autoCheckpoint":{"type":"boolean"},"verify":verify,"waitMs":&nonneg,"requestId":&id}}),
        call: |ctx, scope, args| Box::pin(edit(ctx, scope, args)),
    }]
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerifySpec {
    command: String,
    args: Option<Vec<String>>,
    cwd: Option<String>,
    wait_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EditArgs {
    thread_id: String,
    operations: Vec<RawOp>,
    #[serde(default)]
    auto_checkpoint: bool,
    verify: Option<VerifySpec>,
    #[serde(rename = "waitMs")]
    _wait_ms: Option<u64>,
    #[serde(rename = "requestId")]
    _request_id: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PatchSpec {
    old_text: String,
    new_text: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawOp {
    op: String,
    path: String,
    content: Option<String>,
    to: Option<String>,
    old_text: Option<String>,
    new_text: Option<String>,
    replace_all: Option<bool>,
    patches: Option<Vec<PatchSpec>>,
}

#[derive(Clone)]
enum OpKind {
    Write(String),
    Patch(Vec<PatchSpec>),
    Move(String),
    Delete,
}

#[derive(Clone)]
struct ParsedOp {
    path: String,
    kind: OpKind,
}

fn parse_ops(raw_ops: Vec<RawOp>) -> Result<Vec<ParsedOp>, McpError> {
    if raw_ops.is_empty() || raw_ops.len() > MAX_OPS {
        return Err(error("`operations` must contain between 1 and 20 items"));
    }
    let mut out = Vec::with_capacity(raw_ops.len());
    for (idx, op) in raw_ops.into_iter().enumerate() {
        let (has_c, has_t, has_ps) = (op.content.is_some(), op.to.is_some(), op.patches.is_some());
        let has_p = op.old_text.is_some() || op.new_text.is_some() || op.replace_all.is_some();
        let kind = match op.op.as_str() {
            "write" if !has_t && !has_p && !has_ps => {
                let content = op
                    .content
                    .ok_or_else(|| error(format!("Op {idx}: missing `content`")))?;
                if content.len() > MAX_FILE_BYTES {
                    return Err(error(format!("Op {idx}: file write exceeds 2 MiB limit")));
                }
                OpKind::Write(content)
            }
            "patch" if !has_c && !has_t => {
                let patches = match op.patches {
                    Some(_) if has_p => {
                        return Err(error(format!(
                            "Op {idx}: use either `patches` or `oldText`/`newText`"
                        )));
                    }
                    Some(list) if list.is_empty() => {
                        return Err(error(format!("Op {idx}: `patches` must not be empty")));
                    }
                    Some(list) => list,
                    None => vec![PatchSpec {
                        old_text: op
                            .old_text
                            .ok_or_else(|| error(format!("Op {idx}: missing `oldText`")))?,
                        new_text: op
                            .new_text
                            .ok_or_else(|| error(format!("Op {idx}: missing `newText`")))?,
                        replace_all: op.replace_all.unwrap_or(false),
                    }],
                };
                if patches.iter().any(|p| p.old_text.is_empty()) {
                    return Err(error(format!("Op {idx}: `oldText` must not be empty")));
                }
                OpKind::Patch(patches)
            }
            "move" if !has_c && !has_p && !has_ps => OpKind::Move(
                op.to
                    .ok_or_else(|| error(format!("Op {idx}: missing `to`")))?,
            ),
            "delete" if !has_c && !has_t && !has_p && !has_ps => OpKind::Delete,
            "write" | "patch" | "move" | "delete" => {
                return Err(error(format!(
                    "Op {idx}: unexpected fields for `{}`",
                    op.op
                )));
            }
            other => return Err(error(format!("Op {idx}: unsupported op `{other}`"))),
        };
        out.push(ParsedOp {
            path: op.path,
            kind,
        });
    }
    Ok(out)
}

type PlannedStep = (DiskOp, Value, Value, Option<(u64, [u8; 32])>);

#[path = "edit_approval.rs"]
mod edit_approval;
use edit_approval::*;

fn remaining_ms(deadline: Instant, cap: Option<u64>) -> u64 {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_millis();
    cap.unwrap_or(u64::MAX).min(remaining as u64)
}

async fn lock_for_edit<'a>(
    lock: &'a Mutex<()>,
    deadline: Instant,
    busy: &'static str,
) -> Result<MutexGuard<'a, ()>, McpError> {
    if Instant::now() >= deadline {
        return lock.try_lock().map_err(|_| error(busy));
    }
    timeout_at(deadline, lock.lock())
        .await
        .map_err(|_| error(busy))
}

async fn edit(
    ctx: &Arc<ExternalMcpContext>,
    scope: &McpInvocationScope,
    args: Value,
) -> ResultValue {
    let deadline = Instant::now() + direct::wait_ms(&args);
    let input: EditArgs = serde_json::from_value(args.clone()).map_err(error)?;
    let thread_id = input.thread_id.trim();
    let parsed = parse_ops(input.operations)?;
    let session = direct::active(ctx, scope, thread_id)?;
    if let Some(spec) = &input.verify {
        validate_verify(&session.root, spec)?;
    }
    let prompt = if session.mode == RuntimeMode::ApprovalRequired {
        Some(approval_prompt(&parsed)?)
    } else {
        None
    };
    let root = session.root.clone();
    let plan = tokio::task::spawn_blocking(move || plan_batch(&root, &parsed))
        .await
        .map_err(error)??;
    if let Some(prompt) = prompt {
        let mut approval = args;
        approval["priorContent"] = json!(prior_content_hash(&plan));
        if let Some(pending) = approve_edit(ctx, &session, approval, &prompt, deadline).await? {
            return Ok(pending);
        }
    }
    let (sequence, changes, checkpoint_id) = {
        let _gate = lock_for_edit(
            &session.gate,
            deadline,
            "Direct session busy, edits not applied",
        )
        .await?;
        let active = direct::active(ctx, scope, thread_id)?;
        if !Arc::ptr_eq(&session, &active) {
            return Err(direct::denied());
        }
        let _edits = lock_for_edit(
            &ctx.shell.direct.edits,
            deadline,
            "Workspace busy, edits not applied",
        )
        .await?;
        let checkpoint_id = if input.auto_checkpoint {
            let cp = tools_direct_session::checkpoint(ctx, &active, &Value::Null).await?;
            Some(cp["checkpointId"].clone())
        } else {
            None
        };
        let s = active.clone();
        let (transaction, rows, changes) = tokio::task::spawn_blocking(move || {
            let mut transaction = EditTransaction::default();
            let (mut rows, mut changes) = (Vec::new(), Vec::new());
            for (disk, card, summary, move_src) in plan {
                if s.cancel.is_cancelled() {
                    return Err(direct::denied());
                }
                if let (DiskOp::Move { from, .. }, Some(expected)) = (&disk, move_src)
                    && hash_file(from)? != expected
                {
                    return Err(error(
                        "File changed since edit validation. Review the workspace and retry.",
                    ));
                }
                transaction.apply(&s.root, disk)?;
                rows.push(("turn-item.updated", direct::item(&s, card)));
                changes.push(summary);
            }
            Ok((transaction, rows, changes))
        })
        .await
        .map_err(error)??;
        let sequence = direct::commit(ctx, &active, rows).await?;
        transaction.commit();
        (sequence, changes, checkpoint_id)
    };
    let verify = match input.verify {
        Some(spec) => {
            #[cfg(test)]
            if let Some(barrier) = session.before_verify.get() {
                barrier.wait().await;
                barrier.wait().await;
            }
            let mut cmd =
                json!({"mode": "run", "threadId": session.thread, "command": spec.command});
            if let Some(a) = spec.args {
                cmd["args"] = json!(a);
            }
            if let Some(c) = spec.cwd {
                cmd["cwd"] = json!(c);
            }
            cmd["waitMs"] = json!(remaining_ms(deadline, spec.wait_ms));
            let result = tools_direct_exec::execute(ctx, scope, cmd, Some(&session)).await;
            Some(match result {
                Ok(mut res) => {
                    if res["status"] == "approval_pending" {
                        res["retryTool"] = json!("coop_direct_exec");
                    }
                    res
                }
                Err(e) => {
                    let msg = e.to_string();
                    let err = if msg.len() > 2048 {
                        "Request failed"
                    } else {
                        &msg
                    };
                    json!({"status": "error", "error": err})
                }
            })
        }
        None => None,
    };
    let mut out = json!({
        "status": "applied", "threadId": session.thread, "sequence": sequence,
        "applied": changes.len(), "changes": changes
    });
    if let Some(id) = checkpoint_id {
        out["checkpointId"] = id;
    }
    if let Some(res) = verify {
        out["verify"] = res;
    }
    Ok(out)
}

#[path = "edit_plan.rs"]
mod edit_plan;
use edit_plan::{DiskOp, plan_batch, symlink_err};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn locks_share_one_budget_and_zero_wait_can_still_take_a_free_lock()
    -> Result<(), McpError> {
        let gate = Mutex::new(());
        let edits = Mutex::new(());
        let deadline = Instant::now() + Duration::from_millis(100);
        let blocked = edits.lock().await;
        tokio::time::advance(Duration::from_millis(80)).await;
        let _gate = lock_for_edit(&gate, deadline, "gate").await?;
        assert!(lock_for_edit(&edits, deadline, "edits").await.is_err());
        assert!(Instant::now() <= deadline + Duration::from_millis(1));
        let now = Instant::now();
        assert!(lock_for_edit(&gate, deadline, "gate").await.is_err());
        drop(blocked);
        let _edit = lock_for_edit(&edits, deadline, "edits").await?;
        assert_eq!(Instant::now(), now);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn verify_wait_cannot_extend_the_edit_deadline() {
        let deadline = Instant::now() + direct::wait_ms(&json!({"waitMs": 1000}));
        tokio::time::advance(Duration::from_millis(700)).await;
        assert_eq!(remaining_ms(deadline, None), 300);
        assert_eq!(remaining_ms(deadline, Some(5000)), 300);
        assert_eq!(remaining_ms(deadline, Some(50)), 50);
        tokio::time::advance(Duration::from_millis(301)).await;
        assert_eq!(remaining_ms(deadline, Some(5000)), 0);
    }
}
