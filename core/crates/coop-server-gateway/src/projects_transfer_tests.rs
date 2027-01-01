use super::*;
use std::sync::Barrier;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn concurrent_promotion_and_delete_never_remove_an_adopted_scratch_directory() -> TestResult {
    let home = Home(std::env::temp_dir().join(format!("scratch-race-{}", random_hex(16))));
    let scratch = home.0.join("scratch");
    fs::create_dir(&home.0)?;
    fs::create_dir(&scratch)?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
    let shell = ShellStore::new(db.clone(), home.0.clone());
    let terminals = TerminalRpcHandler::new(Default::default(), String::new());
    shell.mutate_project(&json!({"type":"project.create","projectId":"scratch",
        "title":"Scratch","workspaceRoot":scratch}))?;
    for tid in ["race", "promote", "delete", "shared"] {
        let folder = scratch.join(format!("draft-{tid}"));
        fs::create_dir(&folder)?;
        fs::write(folder.join("content"), tid)?;
        let request =
            json!({"threadId":tid,"projectId":"scratch","title":"Draft","worktreePath":folder});
        shell.launch_thread(&request)?;
        let promote = || shell.promote_scratch_at(&request, &scratch);
        let delete = || shell.delete_scratch_at(&request, &terminals, &scratch);
        if tid == "shared" {
            shell.launch_thread(&json!({"threadId":"other","projectId":"scratch",
                "title":"Shared","worktreePath":folder}))?;
            assert!(delete()?["folderCleanupError"].is_string());
            assert_eq!(fs::read_to_string(folder.join("content"))?, tid);
            assert!(shell.thread_projection("other").is_ok());
            continue;
        }
        let (adopted, deleted) = match tid {
            "promote" => (promote(), delete()),
            "delete" => {
                let result = delete();
                (promote(), result)
            }
            _ => {
                let ready = Barrier::new(2);
                std::thread::scope(|scope| {
                    let worker = scope.spawn(|| {
                        ready.wait();
                        promote()
                    });
                    ready.wait();
                    let result = delete();
                    worker.join().map(|adopted| (adopted, result))
                })
                .map_err(|_| "promotion panicked")?
            }
        };
        assert_ne!(
            adopted.is_ok(),
            deleted.is_ok(),
            "{tid}: {adopted:?} {deleted:?}"
        );
        if let Ok(project) = adopted {
            assert_ne!(tid, "delete");
            assert_eq!(
                shell.thread_projection(tid)?["thread"]["projectId"],
                project["projectId"]
            );
            assert_eq!(fs::read_to_string(folder.join("content"))?, tid);
        } else {
            assert_ne!(tid, "promote");
            assert!(deleted?["folderCleanupError"].is_null());
            assert!(shell.thread_projection(tid).is_err());
            assert!(!folder.exists());
        }
    }
    for entry in fs::read_dir(scratch)? {
        assert!(
            !entry?
                .file_name()
                .to_string_lossy()
                .starts_with(".coop-delete-")
        );
    }
    db.shutdown()?;
    Ok(())
}
