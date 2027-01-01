use super::*;
use coop_sqlite::SqliteKernel;
use std::{fs, sync::OnceLock};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Race {
    Stop,
    ReleaseThenStop,
    StopThenRestart,
}

async fn stop_after_binding(race: Race) -> TestResult {
    const CHILD: &str = "thread:delegated-task:bound";
    let home = Home(std::env::temp_dir().join(format!("delegate-{}", crate::random_hex(12))));
    let root = home.0.join("repo");
    fs::create_dir_all(&root)?;
    fs::create_dir(home.0.join("userdata"))?;
    fs::write(
        home.0.join("userdata/settings.json"),
        serde_json::to_vec(&json!({
            "providerInstances":{"codex":{"driver":"codex","enabled":true,"config":{"setupMode":"managed"}}}
        }))?,
    )?;
    git(&root, &["init", "-b", "main"]).await?;
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-m",
            "base",
        ],
    )
    .await?;
    let list = ["worktree", "list", "--porcelain"];
    let before = git(&root, &list).await?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("userdata/test.sqlite"))?);
    let shell = ShellStore::new(db, home.0.clone());
    shell.allow_unattached_runs();
    shell.mutate_project(&json!({"type":"project.create","commandId":"project",
        "projectId":"p","title":"test","workspaceRoot":root}))?;
    shell.launch_thread(
        &json!({"threadId":"parent","commandId":"parent","projectId":"p",
        "title":"parent","runtimeMode":"approval-required","interactionMode":"default",
        "initialMessage":{"messageId":"prompt","text":"start","attachments":[]}}),
    )?;
    let parent = shell.thread_projection("parent")?;
    let run = &parent["runs"][0];
    let cmd = json!({"type":"delegated_task.request","commandId":"bound","parentThreadId":"parent",
        "parentRunId":run["id"],"parentNodeId":run["rootNodeId"],"task":"check",
        "modelSelection":{"instanceId":"codex","model":"test"},"runtimeMode":"approval-required",
        "interactionMode":"default","createdBy":"agent","creationSource":"mcp",
        "approvalDelegation":"user","completionWake":"never","maxRuntimeModeCeiling":"approval-required"});

    // Commit the competing commands in the authorization callback immediately after bind.
    // Leave authorization valid so release and fail both reach the real decider.
    let bound = OnceLock::new();
    let check = || {
        if bound.get().is_some() {
            return Ok(());
        }
        let Ok(child) = shell.thread_projection(CHILD) else {
            return Ok(());
        };
        if !child["thread"]["worktreePath"].is_string() {
            return Ok(());
        }
        assert_eq!(child["runs"][0]["status"], "preparing");
        if race == Race::ReleaseThenStop {
            shell
                .dispatch_command(
                    &json!({"type":"prepared-run.release","commandId":"other-release",
                    "threadId":CHILD,"runId":"run:bound"}),
                )
                .map_err(|e| invalid(&e.to_string()))?;
        }
        shell
            .force_stop(&json!({"threadId":"parent","runId":run["id"]}))
            .map_err(|e| invalid(&e.to_string()))?;
        if race == Race::StopThenRestart {
            shell
                .dispatch_command(&json!({"type":"message.dispatch","commandId":"next",
                    "threadId":CHILD,"messageId":"next-message","text":"continue",
                    "attachments":[],"dispatchMode":{"type":"start_immediately"}}))
                .map_err(|e| invalid(&e.to_string()))?;
        }
        bound.set(child["thread"].clone()).map_err(|_| denied())
    };
    let result = dispatch(&shell, &parent["thread"], cmd, false, Some(&check)).await;
    assert!(result.is_err());
    let Some(binding) = bound.get() else {
        return Err(format!("stop did not commit after binding: {result:?}").into());
    };
    let path = Path::new(required(binding, "worktreePath")?);
    let child = shell.thread_projection(CHILD)?;
    assert_eq!(
        shell.thread_projection("parent")?["runs"][0]["status"],
        "interrupted"
    );
    assert_eq!(child["runs"][0]["id"], "run:bound");
    assert_eq!(child["runs"][0]["status"], "interrupted");
    if race == Race::Stop {
        assert!(child["thread"]["worktreePath"].is_null());
        assert!(child["thread"]["branch"].is_null());
        assert!(!path.try_exists()?);
        assert_eq!(git(&root, &list).await?, before);
        assert!(
            git(&root, &["branch", "--list", "coop/delegate-*"])
                .await?
                .is_empty()
        );
    } else {
        if race == Race::StopThenRestart {
            assert_eq!(child["runs"][1]["status"], "starting");
        }
        assert_eq!(child["thread"]["worktreePath"], binding["worktreePath"]);
        assert_eq!(child["thread"]["branch"], binding["branch"]);
        assert!(path.join(".git").is_file());
        assert_eq!(
            git(path, &["branch", "--show-current"]).await?.trim(),
            required(binding, "branch")?
        );
    }
    Ok(())
}

#[tokio::test]
async fn committed_parent_stop_discards_unreleased_checkout() -> TestResult {
    stop_after_binding(Race::Stop).await
}

#[tokio::test]
async fn committed_parent_stop_preserves_released_checkout() -> TestResult {
    stop_after_binding(Race::ReleaseThenStop).await
}

#[tokio::test]
async fn committed_parent_stop_preserves_successor_checkout() -> TestResult {
    stop_after_binding(Race::StopThenRestart).await
}
