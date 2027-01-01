use super::super::Preferences;
use super::*;
use crate::mobile_files::MobileFileResponse;
use crate::ws_rpc_shell_store::ShellStore;
use coop_sqlite::SqliteKernel;
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(project: &Path, args: &[&str]) -> TestResult {
    let mut cmd = coop_process_guard::silent_command("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    let output = cmd
        .current_dir(project)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()?;
    assert!(
        output.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[tokio::test]
async fn explicit_folder_survives_worktree_revocation_during_cached_read() -> TestResult {
    let dir = std::env::temp_dir().join(format!("mobile-grant-{}", crate::auth::random_hex(12)));
    fs::create_dir(&dir)?;
    let home = Home(strip_verbatim(&dir.canonicalize()?));
    let project = home.0.join("project");
    let checkout = home.0.join("worktrees").join("project").join("feature");
    fs::create_dir(&project)?;
    git(&project, &["init", "-b", "main"])?;
    git(&project, &["commit", "--allow-empty", "-m", "base"])?;
    git(
        &project,
        &[
            "worktree",
            "add",
            "--detach",
            "../worktrees/project/feature",
            "HEAD",
        ],
    )?;
    let registration = project.join(".git/worktrees/feature/gitdir");
    let backlink = fs::read(&registration)?;
    fs::write(checkout.join("data"), b"data")?;
    let private = checkout.join("excluded");
    let sqlite = Arc::new(SqliteKernel::open(&home.0.join("test.sqlite"))?);
    let shell = ShellStore::new(sqlite.clone(), home.0.clone());
    shell.mutate_project(&json!({
        "type":"project.create","projectId":"p","workspaceRoot":project
    }))?;
    let files = Arc::new(MobileFilesService::new(MobileFilesConfig {
        excluded_dirs: vec![private.clone()],
        ..Default::default()
    }));
    let mut control = MobileControl {
        sqlite,
        file: home.0.join("userdata/mobile-access.json"),
        prefs: Preferences {
            enabled: true,
            file_mode: MobileFileMode::Folders,
            folders: vec![checkout.clone()],
            ..Default::default()
        },
        added_host: None,
    };
    control.update_roots(&files).await?;
    let name = checkout.display().to_string();
    let listing = files
        .handle_request(MobileFileRequest::Roots {
            root: None,
            path: None,
        })
        .await?;
    let MobileFileResponse::Json(listing) = listing else {
        return Err("expected root listing".into());
    };
    let entries: coop_contracts::MobileFileEntries = serde_json::from_value(listing)?;
    assert_eq!(
        entries
            .entries
            .iter()
            .filter(|entry| entry.name == name)
            .count(),
        1
    );
    let snapshot = files.config_snapshot();
    assert!(snapshot.worktrees.contains_key(&checkout));
    let read = |path: &str| MobileFileRequest::Read {
        root: Some(name.clone()),
        path: Some(path.to_owned()),
    };
    let revision = open_regular_nofollow(&checkout.join("data"))?.1.revision();
    let mut removed = None;
    let chunk = files.read_chunk_with_hook(
        Some(&name),
        Some("data"),
        0,
        2,
        &revision,
        Some(|_: &Path| removed = Some(fs::remove_file(&registration))),
    )?;
    removed.ok_or("read hook did not run")??;
    assert!(matches!(chunk, MobileFileResponse::Bytes { bytes, .. } if bytes == "da"));
    let response = files.handle_request(read("data")).await?;
    assert!(matches!(response, MobileFileResponse::Bytes { bytes, .. } if bytes == "data"));
    fs::create_dir(&private)?;
    fs::write(private.join("secret"), b"private")?;
    assert!(files.handle_request(read("excluded/secret")).await.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(checkout.join("data"), checkout.join("alias"))?;
        assert!(files.handle_request(read("alias")).await.is_err());
    }
    assert!(Arc::ptr_eq(&snapshot, &files.config_snapshot()));

    fs::write(&registration, backlink)?;
    control.prefs.folders.clear();
    control.update_roots(&files).await?;
    files.handle_request(read("data")).await?;
    fs::remove_file(registration)?;
    assert!(files.handle_request(read("data")).await.is_err());
    Ok(())
}
