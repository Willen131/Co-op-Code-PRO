use super::*;
use coop_mcp::McpThreadScope;
use coop_process_guard::{GuardedChild, SpawnSpec};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;

pub(super) fn allowed(mode: &str, interaction: &str, tags: &Value) -> bool {
    matches!(mode, "auto" | "full-access")
        && interaction == "default"
        && tags.as_array().is_some_and(|tags| {
            tags.iter().all(|tag| {
                tag.as_str()
                    .is_some_and(|s| !matches!(s, "coop:read-only" | "read-only"))
            })
        })
}

fn working_dir(root: &Path, requested: &str) -> Result<PathBuf, McpError> {
    if !root.is_absolute() {
        return Err(denied());
    }
    let root = root
        .canonicalize()
        .map_err(|_| invalid("Workspace unavailable."))?;
    let cwd = root
        .join(requested.trim())
        .canonicalize()
        .map_err(|_| invalid("Directory unavailable."))?;
    if !cwd.starts_with(root) || !cwd.is_dir() {
        return Err(denied());
    }
    Ok(crate::workspace_roots::strip_verbatim(&cwd))
}

fn start(command: &str, cwd: PathBuf) -> Result<GuardedChild, McpError> {
    #[cfg(windows)]
    let (program, args) = (
        PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(denied)?)
            .join("System32")
            .join("cmd.exe"),
        vec!["/d".into(), "/s".into(), "/c".into(), command.into()],
    );
    #[cfg(not(windows))]
    let (program, args) = (PathBuf::from("/bin/sh"), vec!["-c".into(), command.into()]);
    GuardedChild::spawn(SpawnSpec {
        program,
        args,
        cwd: Some(cwd),
        env_clear: false,
        envs: vec![],
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(|_| invalid("Unable to start workspace command."))
}

async fn capture(
    mut child: GuardedChild,
    timeout: Duration,
) -> Result<(i32, bool, String, bool), McpError> {
    let mut stdout = child.take_stdout().ok_or_else(denied)?;
    let mut stderr = child.take_stderr().ok_or_else(denied)?;
    let mut output = Vec::new();
    let mut clamped = false;
    let read = async {
        let mut a = [0u8; 8192];
        let mut b = [0u8; 8192];
        let (mut open_a, mut open_b) = (true, true);
        while open_a || open_b {
            let bytes = tokio::select! {
                n=stdout.read(&mut a),if open_a=>{
                    let n=n?;
                    open_a=n>0;
                    &a[..n]
                }
                n=stderr.read(&mut b),if open_b=>{
                    let n=n?;
                    open_b=n>0;
                    &b[..n]
                }
            };
            let remaining = 2 * 1024 * 1024 - output.len();
            clamped |= bytes.len() > remaining;
            output.extend_from_slice(&bytes[..bytes.len().min(remaining)]);
        }
        Ok::<(), std::io::Error>(())
    };
    let (code, timed_out) = match tokio::time::timeout(timeout, async {
        let (status, ()) = tokio::try_join!(
            async { child.wait().await.map_err(|_| invalid("Command failed.")) },
            async {
                read.await
                    .map_err(|_| invalid("Unable to read command output."))
            }
        )?;
        Ok::<_, McpError>(status.code().unwrap_or(1))
    })
    .await
    {
        Ok(result) => (result?, false),
        Err(_) => {
            child
                .kill_tree()
                .map_err(|_| invalid("Unable to terminate workspace command."))?;
            (124, true)
        }
    };
    Ok((
        code,
        timed_out,
        String::from_utf8_lossy(&output).into_owned(),
        clamped,
    ))
}

pub(super) async fn run(
    services: &Services,
    caller: &McpThreadScope,
    id: ThreadId,
    args: &Value,
) -> ResultValue {
    let command = args["command"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Missing command."))?;
    let directory = args["cwd"].as_str().unwrap_or_default().to_owned();
    let timeout = args["timeoutMs"]
        .as_i64()
        .unwrap_or(60000)
        .clamp(500, 300000);
    let caller = caller.clone();
    let shell = services.shell.clone().ok_or_else(denied)?;
    let started = Instant::now();
    let (child, root) = start_for_caller(shell, caller, command.to_owned(), directory).await?;
    let (code, timed_out, output, clamped) = capture(child, Duration::from_millis(timeout as u64)).await?;
    let folded = services.diet.store_and_fold(&StoreAndFoldInput {
        thread_id: id,
        text: &output,
        tool_name: Some("coop_smart_exec"),
        command: Some(command),
        exit_code: Some(code),
        workspace_root: Some(&root),
        threshold_chars: None,
    });
    let mut result = json!({"exitCode":code,"timedOut":timed_out,"durationMs":started.elapsed().as_millis(),
        "clamped":clamped || folded.clamped,"output":folded.result.text,"savedChars":folded.result.saved_chars,"estimatedTokensSaved":folded.result.estimated_tokens_saved});
    if let Some(reference) = folded.ref_id {
        result["refId"] = json!(reference);
    }
    Ok(result)
}

async fn start_for_caller(
    shell: Arc<crate::ws_rpc_shell_store::ShellStore>,
    caller: McpThreadScope,
    line: String,
    directory: String,
) -> Result<(GuardedChild, String), McpError> {
    tokio::task::spawn_blocking(move || {
        shell.sqlite().read(|db| {
            let (mode,interaction,tags,root,worktree):(String,String,String,String,Option<String>)=db.query_row(
                "SELECT CASE WHEN json_extract(r.payload_json,'$.presetReadOnly') IS 1
                      OR (json_type(r.payload_json,'$.presetRuntimeModeCeiling') IS NOT NULL
                          AND coalesce(json_extract(r.payload_json,'$.presetRuntimeModeCeiling'),'') NOT IN ('auto','full-access'))
                      OR (json_type(r.payload_json,'$.presetInteractionModeCeiling') IS NOT NULL
                          AND json_extract(r.payload_json,'$.presetInteractionModeCeiling') IS NOT 'default')
                      THEN 'approval-required' ELSE t.runtime_mode END,
                 t.interaction_mode,coalesce(json_extract(t.payload_json,'$.tags'),'[]'),
                 p.workspace_root,json_extract(t.payload_json,'$.worktreePath')
                 FROM orchestration_v2_projection_threads t
                 JOIN projection_projects p ON p.project_id=t.project_id
                 JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
                 WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL
                   AND p.deleted_at IS NULL AND p.archived_at IS NULL
                   AND coalesce(nullif(t.provider_instance_id,''),json_extract(t.payload_json,'$.providerInstanceId'),t.default_provider)=?2
                   AND coalesce(nullif(r.provider_instance_id,''),r.provider)=?2
                   AND r.status IN ('starting','running','waiting') AND r.completed_at IS NULL
                 ORDER BY r.ordinal DESC LIMIT 1",
                [&caller.thread_id,&caller.provider_instance_id],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))?;
            let tags=serde_json::from_str(&tags).unwrap_or(Value::Null);
            if !allowed(&mode,&interaction,&tags) {return Ok(Err(denied()));}
            let root=worktree.unwrap_or(root);
            Ok(working_dir(Path::new(&root),&directory).and_then(|cwd|start(&line,cwd)).map(|child|(child,root)))
        }).map_err(|_|denied())?
    }).await.map_err(|_|denied())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn captures_guarded_output_in_the_workspace_and_rejects_escape()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("smart-exec-{}", crate::random_hex(12)));
        std::fs::create_dir_all(&root)?;
        let db = Arc::new(coop_sqlite::SqliteKernel::open(&root.join("state.sqlite"))?);
        let shell = Arc::new(crate::ws_rpc_shell_store::ShellStore::new(db, root.clone()));
        shell.allow_unattached_runs();
        shell.mutate_project(
            &json!({"type":"project.create","projectId":"p","title":"Test","workspaceRoot":root}),
        )?;
        shell.launch_thread(&json!({"threadId":"t","commandId":"create","projectId":"p","title":"Caller",
            "runtimeMode":"auto","initialMessage":{"messageId":"msg","text":"hello","attachments":[]}}))?;
        let run = |instance: &str, cwd: &str| {
            start_for_caller(
                shell.clone(),
                McpThreadScope {
                    thread_id: "t".into(),
                    provider_instance_id: instance.into(),
                    provider_session_id: "s".into(),
                    profile_tier: coop_mcp::McpProfileTier::SmartTiered,
                    read_only: false,
                    subagent: false,
                    prewarmed_groups: vec![],
                },
                "echo smart-output".into(),
                cwd.into(),
            )
        };
        assert!(run("codex", "..").await.is_err());
        assert!(run("other", ".").await.is_err());
        let (child, _) = run("codex", ".").await?;
        let (status, timed_out, out, clamped) = capture(child, Duration::from_secs(10)).await?;
        shell.sqlite().submit_write(|db| {
            let updated = db.execute("UPDATE orchestration_v2_projection_runs
                SET payload_json=json_set(payload_json,'$.presetRuntimeModeCeiling','approval-required')
                WHERE thread_id='t'", [])?;
            assert_eq!(updated, 1);
            Ok(())
        })?;
        assert!(run("codex", ".").await.is_err());
        shell.sqlite().submit_write(|db|{
            db.execute("UPDATE orchestration_v2_projection_runs SET payload_json=json_remove(payload_json,'$.presetRuntimeModeCeiling') WHERE thread_id='t'",[])?;
            db.execute("UPDATE orchestration_v2_projection_threads SET interaction_mode='plan' WHERE thread_id='t'",[])?;
            Ok(())
        })?;
        assert!(run("codex", ".").await.is_err());
        drop(shell);
        std::fs::remove_dir_all(&root)?;
        assert_eq!(status, 0);
        assert!(!timed_out && !clamped);
        assert_eq!(out.trim(), "smart-output");
        Ok(())
    }
}
