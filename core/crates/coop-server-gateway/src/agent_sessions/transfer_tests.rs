use super::*;
use crate::{ws_rpc_shell_store::ShellStore, ws_rpc_terminal::TerminalRpcHandler};
use std::sync::Arc;
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fixture() -> TestResult<(Home, ShellStore)> {
    fixture_in(std::env::temp_dir())
}
fn scratch_fixture() -> TestResult<(Home, ShellStore)> {
    let root = std::env::var_os("COOP_TEST_SCRATCH_ROOT")
        .filter(|path| !path.is_empty())
        .map_or_else(std::env::temp_dir, PathBuf::from);
    fixture_in(root)
}
fn fixture_in(root: PathBuf) -> TestResult<(Home, ShellStore)> {
    // Keep the isolated drive root supplied by the test runner. Canonicalizing
    // a SUBST drive here would put the scratch home back under the source repo.
    let root = std::path::absolute(root)?;
    let home = Home(plain_disk_path(&root).join(format!("import-{}", crate::random_hex(12))));
    fs::create_dir(&home.0)?;
    fs::create_dir(home.0.join("userdata"))?;
    let shell = ShellStore::new(
        Arc::new(coop_sqlite::SqliteKernel::open(
            &home.0.join("userdata/statev2.sqlite"),
        )?),
        home.0.clone(),
    );
    shell.allow_unattached_runs();
    Ok((home, shell))
}
#[test]
fn transfer_images_replay_original_ids_and_reject_invalid_batches() -> TestResult {
    let (home, shell) = fixture()?;
    let image = json!({"type":"image","name":"a.png","mimeType":"image/png","sizeBytes":3,"dataUrl":"data:image/png;base64,YWJj"});
    let mut p = json!({"threadId":"Test:thread","messageId":"m","attachments":[image,image]});
    p["attachments"][1]["sizeBytes"] = json!(4);
    assert!(shell.persist_images(&p).is_err());
    let id = "test-thread-0f1e0359-ddf1-b906-4512-683d7b4dbabe";
    let path = home
        .0
        .join("userdata/attachments")
        .join(format!("{id}.png"));
    assert!(!path.exists());
    p["attachments"] = json!([image]);
    let saved = shell.persist_images(&p)?;
    assert_eq!(saved["attachments"][0]["id"], id);
    assert_eq!(shell.persist_images(&p)?, saved);
    assert_eq!(fs::read(path)?, b"abc");
    assert!(saved["attachments"][0].get("dataUrl").is_none());
    Ok(())
}

#[test]
fn launch_creates_registered_git_worktree() -> TestResult {
    let (home,shell) = fixture()?;
    let repo = home.0.join("repo");
    fs::create_dir(&repo)?;
    let git = |args:&[&str]| -> TestResult {
        let status=std::process::Command::new("git").current_dir(&repo).args(args).status()?;
        assert!(status.success());
        Ok(())
    };
    git(&["init","-q"])?;
    fs::write(repo.join("sample"),"tracked")?;
    git(&["add","sample"])?;
    git(&["-c","user.email=test@example.invalid","-c","user.name=test","commit","-qm","base"])?;
    let custom = home.0.join("custom checkouts");
    fs::write(home.0.join("userdata/settings.json"),json!({"worktreesDirectory":custom}).to_string())?;
    shell.mutate_project(&json!({"type":"project.create","commandId":"create-p","projectId":"p","title":"Project","workspaceRoot":repo,
        "scripts":[{"command":"echo setup >> initialized","runOnWorktreeCreate":true}]}))?;
    let request=json!({"threadId":"wt","commandId":"wt-launch","projectId":"p","title":"Work","workspaceStrategy":{"type":"worktree","baseRef":"HEAD"},"initialMessage":{"text":"hello","attachments":[]}});
    let result=shell.launch_thread(&request)?;
    let path=PathBuf::from(result["projection"]["thread"]["worktreePath"].as_str().ok_or("missing checkout")?);
    assert_eq!(fs::read_to_string(path.join("sample"))?,"tracked");
    assert_eq!(shell.launch_thread(&request)?["projection"]["thread"]["worktreePath"],json!(path));
    assert!(coop_server_runtime::coop_sandbox::is_managed_worktree_checkout(&path, std::slice::from_ref(&custom)));
    assert_eq!(fs::read_to_string(path.join("initialized"))?.trim(),"setup");
    let repo_dir = path.parent().ok_or("missing repo dir")?;
    assert_eq!(fs::read_dir(repo_dir)?.count(),1);
    for (id, script) in [("missing",json!({"runOnWorktreeCreate":true})),
                         ("failed",json!({"command":"exit 1","runOnWorktreeCreate":true}))] {
        shell.mutate_project(&json!({"type":"project.update","commandId":format!("script-{id}"),"projectId":"p","scripts":[script]}))?;
        let mut rejected=request.clone();
        rejected["threadId"]=json!(id);
        rejected["commandId"]=json!(format!("launch-{id}"));
        rejected["workspaceStrategy"]["branch"]=json!(format!("coop/{id}"));
        assert!(shell.launch_thread(&rejected).is_err());
        assert!(shell.thread_projection(id).is_err());
        assert_eq!(fs::read_dir(repo_dir)?.count(),1);
        let status=std::process::Command::new("git").current_dir(&repo)
            .args(["show-ref","--verify","--quiet",&format!("refs/heads/coop/{id}")]).status()?;
        assert_eq!(status.code(),Some(1));
    }
    Ok(())
}

#[test]
fn generated_scratch_folder_survives_replay_and_is_deleted_with_thread() -> TestResult {
    let (home, shell) = scratch_fixture()?;
    let scratch = shell.ensure_scratch_project()?;
    let launch = json!({"threadId":"scratch12345678","commandId":"create-scratch","title":"Draft","projectId":scratch["projectId"]});
    let result = shell.launch_thread(&launch)?;
    let folder = PathBuf::from(result["projection"]["thread"]["worktreePath"].as_str().ok_or("missing scratch path")?);
    assert_eq!(folder.parent(),Some(home.0.join("scratch").as_path()));
    assert!(folder.is_dir());
    assert_eq!(shell.launch_thread(&launch)?["projection"]["thread"]["worktreePath"],json!(folder));
    let terminals = TerminalRpcHandler::new(Default::default(), String::new());
    shell.delete_with_scratch(&json!({"threadId":launch["threadId"],"worktreePath":folder}),&terminals)?;
    assert!(!folder.exists());
    assert!(shell.thread_projection("scratch12345678").is_err());
    Ok(())
}

#[test]
fn transfer_scratch_requires_owned_idle_folders_and_moves_related_threads() -> TestResult {
    let (home, shell) = scratch_fixture()?;
    let scratch = shell.ensure_scratch_project()?;
    let root = home.0.join("scratch");
    let folder = root.join("draft-rootthread");
    fs::create_dir(&folder)?;
    for tid in ["rootthread", "related"] {
        shell.launch_thread(&json!({"threadId":tid,"title":"Draft","projectId":scratch["projectId"],"worktreePath":folder}))?;
    }
    let request = json!({"threadId":"rootthread","worktreePath":folder});
    let terminals = TerminalRpcHandler::new(Default::default(), String::new());
    shell.dispatch_command(&json!({"type":"message.dispatch","commandId":"busy","threadId":"related","messageId":"m","text":"test","attachments":[],"dispatchMode":{"type":"start_immediately"}}))?;
    assert!(shell.promote_scratch(&request).is_err());
    shell.force_stop(&json!({"threadId":"related"}))?;
    let result = shell.promote_scratch(&request)?;
    assert_ne!(result["projectId"], scratch["projectId"]);
    assert_eq!(shell.promote_scratch(&request)?, result);
    for tid in ["rootthread", "related"] {
        let thread = &shell.thread_projection(tid)?["thread"];
        assert_eq!(thread["projectId"], result["projectId"]);
        assert!(thread["worktreePath"].is_null());
    }
    assert!(shell.delete_with_scratch(&request, &terminals).is_err());
    assert!(folder.is_dir());
    // Two-phase deletion: when another unrelated thread shares the folder, deletion commits
    // and reports folderCleanupError without removing the shared folder.
    let shared = root.join("shared-keep1234");
    fs::create_dir(&shared)?;
    for tid in ["keep1234", "other-owner"] {
        shell.launch_thread(&json!({"threadId":tid,"title":"Shared","projectId":scratch["projectId"],"worktreePath":shared}))?;
    }
    let partial = shell.delete_with_scratch(
        &json!({"threadId":"keep1234","worktreePath":shared}),
        &terminals,
    )?;
    assert!(partial["folderCleanupError"].is_string());
    assert!(shared.is_dir());
    assert!(shell.thread_projection("keep1234").is_err());
    let other = root.join("draft-12345678");
    fs::create_dir(&other)?;
    fs::write(other.join("test.txt"), b"test")?;
    shell.launch_thread(&json!({"threadId":"scratch-12345678","title":"Draft","projectId":scratch["projectId"],"worktreePath":other}))?;
    assert!(
        shell
            .delete_with_scratch(
                &json!({"threadId":"scratch-12345678","worktreePath":folder}),
                &terminals
            )
            .is_err()
    );
    let result = shell.delete_with_scratch(
        &json!({"threadId":"scratch-12345678","worktreePath":other}),
        &terminals,
    )?;
    assert!(result["folderCleanupError"].is_null());
    assert!(!other.exists());
    assert!(shell.thread_projection("scratch-12345678").is_err());
    let single = root.join("solo-thread");
    fs::create_dir(&single)?;
    shell.launch_thread(&json!({"threadId":"thread","title":"Solo","projectId":scratch["projectId"],"worktreePath":single}))?;
    let mut updates = shell.subscribe();
    shell.promote_scratch(&json!({"threadId":"thread"}))?;
    assert_eq!(updates.try_recv()?["kind"], "snapshot-required");
    Ok(())
}

#[test]
fn transfer_session_import_is_offline_scoped_and_idempotent() -> TestResult {
    let (home, shell) = fixture()?;
    let repo = home.0.join("repo");
    fs::create_dir(&repo)?;
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"p","title":"test","workspaceRoot":repo}),
    )?;
    let dir = home.0.join(".codex/sessions/2026/12/22");
    fs::create_dir_all(&dir)?;
    let id = "12345678-1234-4abc-8abc-123456789012";
    let text=[json!({"type":"session_meta","timestamp":"2026-12-20T10:00:00Z","payload":{"id":id,"cwd":repo}}),
   json!({"type":"response_item","timestamp":"2026-12-20T10:01:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Hello"}]}}),
   json!({"type":"response_item","timestamp":"2026-12-20T10:02:00Z","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Answer"}]}})]
   .iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    let file = dir.join("rollout-test.jsonl");
    fs::write(&file, &text)?;
    let p = json!({"projectId":"p","expectedWorkspaceRoot":repo});
    assert!(
        import_with(
            &shell,
            &json!({"projectId":"p","expectedWorkspaceRoot":home.0}),
            &home.0,
            &|_| None
        )
        .is_err()
    );
    let call = || import_with(&shell, &p, &home.0, &|_| None);
    assert_eq!(call()?, json!({"importedCount":1,"skippedCount":0}));
    let claude = home.0.join(".claude/projects/folder");
    fs::create_dir_all(&claude)?;
    let records = [
        json!({"type":"user","sessionId":id,"cwd":repo,"timestamp":"2026-12-20T10:00:00Z","message":{"role":"user","content":"Question"}}),
        json!({"type":"assistant","sessionId":id,"cwd":repo,"timestamp":"2026-12-20T10:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"Reply"},{"type":"tool_use","name":"test"}]}}),
    ].map(|v|v.to_string()).join("\n");
    fs::write(claude.join(format!("{id}.jsonl")), records)?;
    assert_eq!(call()?, json!({"importedCount":1,"skippedCount":0}));
    let transcript = shell.thread_projection(&format!("import:claudeAgent:{id}"))?;
    assert_eq!(transcript["messages"][1]["text"], "Reply");
    assert_eq!(transcript["runs"], json!([]));
    let receipts = || {
        shell.sqlite().read(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM orchestration_command_receipts",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
    };
    let before = receipts()?;
    assert_eq!(call()?["importedCount"], 0);
    assert_eq!(before, receipts()?);
    let thread = shell.thread_projection(&format!("import:codex:{id}"))?;
    assert_eq!(thread["messages"][1]["text"], "Answer");
    assert_eq!(thread["turnItems"][0]["text"], "Hello");
    assert_eq!(thread["thread"]["historyOrigin"], "v1_import");
    assert_eq!(thread["runs"], json!([]));
    assert_eq!(fs::read_to_string(file)?, text);
    let count: i64 = shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_effect_outbox",
            [],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(count, 0);
    Ok(())
}
