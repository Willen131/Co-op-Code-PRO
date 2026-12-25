use super::*;
use refs::git;
use std::path::Path;

pub(super) async fn perform(
    shell: &ShellStore,
    scope: &McpInvocationScope,
    input: &Value,
) -> ResultValue {
    let actor = caller(shell, scope)?;
    let tid = &scope.thread.as_ref().ok_or_else(denied)?.thread_id;
    if !actor["worktreePath"].is_null()
        || actor["runtimeMode"] != "full-access"
        || actor["interactionMode"] != "default"
    {
        return Err(denied());
    }
    let active = runs::active(shell, tid)?.ok_or_else(denied)?;
    let status = execute(shell, scope, "coop_worktree_status", &json!({}))?;
    let directory = Path::new(field(&status, "projectWorkspaceRoot")?);
    if !directory.is_absolute() || !directory.join(".git").exists() {
        return Err(invalid("Project root is not a Git checkout."));
    }
    let branch = field(input, "branch")?;
    if branch.starts_with('-') || branch.starts_with("refs/") {
        return Err(invalid("Invalid branch name."));
    }
    git(
        directory,
        &["check-ref-format", &format!("refs/heads/{branch}")],
    )
    .await?;
    let base = if input.get("baseRef").is_some() {
        field(input, "baseRef")?.to_owned()
    } else {
        git(directory, &["symbolic-ref", "--short", "HEAD"])
            .await?
            .trim()
            .to_owned()
    };
    let (dest, sha, remote) = crate::scheduled::worktree::checkout(
        shell.home_dir(),
        directory,
        branch,
        &base,
        input["startFromOrigin"]
            .as_bool()
            .unwrap_or(status["defaultStartFromOrigin"] == true),
    )
    .await
    .map_err(invalid)?;
    let bind = || {
        let current = caller(shell, scope)?;
        if current != actor || runs::active(shell, tid)?.as_ref() != Some(&active) {
            return Err(denied());
        }
        shell.dispatch_command(&json!({"type":"thread.metadata.update","threadId":tid,"commandId":format!("handoff:{}",random_hex(16)),
            "worktreePath":dest,"branch":branch,"expectedWorktreePath":null,"expectedBranch":actor["branch"]}))
            .map_err(|_|invalid("Could not bind worktree."))
    };
    if let Err(error) = bind() {
        if thread(shell, tid).is_ok_and(|row| row["worktreePath"] != dest) {
            crate::scheduled::worktree::rollback(directory, &dest, branch, &sha).await;
        }
        return Err(error);
    }
    let setup = if input["runSetupScript"] == false {
        json!({"status":"skipped"})
    } else if project(shell, field(&actor, "projectId")?)?["scripts"]
        .as_array()
        .is_some_and(|a| a.iter().any(|s| s["runOnWorktreeCreate"] == true))
    {
        json!({"status":"failed","detail":"Setup requires the terminal setup service."})
    } else {
        json!({"status":"no-script"})
    };
    let continuation = if let Some(prompt) = input.get("continuationPrompt") {
        let key = random_hex(16);
        let cmd = json!({"type":"message.dispatch","commandId":key,"threadId":tid,"text":prompt,
            "attachments":[],"messageId":format!("msg:{key}"),"freshContext":true,"dispatchMode":{"type":"queue_after_active"}});
        if shell.dispatch_command(&cmd).is_ok() {
            json!({"status":"scheduled","delivery":if runs::active(shell,tid)?.is_some_and(|r|r["id"]==format!("run:{key}")){"started"}else{"queued"}})
        } else {
            json!({"status":"failed","detail":"Continuation was rejected."})
        }
    } else {
        json!({"status":"skipped"})
    };
    let stop = shell.force_stop(&json!({"threadId":tid,"runId":active["id"]}));
    Ok(
        json!({"worktreePath":dest,"branch":branch,"baseRef":base,"startedFromOrigin":remote,"setupScript":setup,
        "continuation":continuation,"note":if stop.is_ok(){"Thread moved. Stop requested for the previous run."}else{"Thread moved. The previous run could not be interrupted."}}),
    )
}
