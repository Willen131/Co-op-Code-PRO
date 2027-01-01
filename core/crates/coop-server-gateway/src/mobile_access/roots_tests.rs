use super::*;
use crate::auth::random_hex;
use crate::mobile_files::{MobileFileResponse, MobileFilesConfig, MobileFilesService};
use crate::mobile_files_fs::open_regular_nofollow;
use crate::workspace_roots::strip_verbatim;
use crate::ws_rpc_shell_store::ShellStore;
use coop_contracts::MobileFileRequest;
use coop_sqlite::SqliteKernel;
use std::fs;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Home(PathBuf);

impl Home {
    fn new() -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!("mobile-roots-{}", random_hex(12)));
        fs::create_dir(&path)?;
        Ok(Self(strip_verbatim(&fs::canonicalize(path)?)))
    }

    async fn service(&self, project: &Path) -> TestResult<(Arc<MobileFilesService>, ShellStore)> {
        let sqlite = Arc::new(SqliteKernel::open(&self.0.join("test.sqlite"))?);
        let shell = ShellStore::new(sqlite.clone(), self.0.clone());
        shell.mutate_project(&json!({
            "type":"project.create","projectId":"p","workspaceRoot":project
        }))?;
        let files = Arc::new(MobileFilesService::new(MobileFilesConfig {
            excluded_dirs: vec![project.join("later")],
            ..Default::default()
        }));
        let control = MobileControl {
            sqlite,
            file: self.0.join("userdata/mobile-access.json"),
            prefs: Preferences {
                enabled: true,
                ..Default::default()
            },
            added_host: None,
        };
        control.update_roots(&files).await?;
        *files.control.lock().await = Some(control);
        Ok((files, shell))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read(root: &Path, path: &str) -> MobileFileRequest {
    MobileFileRequest::Read {
        root: Some(root.display().to_string()),
        path: Some(path.to_owned()),
    }
}

#[tokio::test]
async fn mobile_chunks_reuse_discovery_and_reject_mid_read_project_revocation() -> TestResult {
    let home = Home::new()?;
    let project = home.0.join("project");
    fs::create_dir(&project)?;
    let path = project.join("data");
    fs::write(&path, b"data")?;
    let revision = open_regular_nofollow(&path)?.1.revision();
    let (files, shell) = home.service(&project).await?;
    let snapshot = files.config_snapshot();
    let name = project.display().to_string();
    let chunk = |offset| MobileFileRequest::Chunk {
        root: Some(name.clone()),
        path: Some("data".into()),
        offset,
        length: 2,
        revision: revision.clone(),
    };
    let (a, b) = tokio::try_join!(
        files.handle_request(chunk(0)),
        files.handle_request(chunk(2))
    )?;
    assert!(matches!(a, MobileFileResponse::Bytes { bytes, .. } if bytes == "da"));
    assert!(matches!(b, MobileFileResponse::Bytes { bytes, .. } if bytes == "ta"));
    assert!(Arc::ptr_eq(&snapshot, &files.config_snapshot()));

    let mut deleted = None;
    let result = files.read_chunk_with_hook(
        Some(&name),
        Some("data"),
        0,
        2,
        &revision,
        Some(|_: &Path| {
            deleted = Some(shell.mutate_project(&json!({"type":"project.delete","projectId":"p"})));
        }),
    );
    deleted.ok_or("read hook did not run")??;
    assert!(result.is_err());
    assert!(files.handle_request(chunk(0)).await.is_err());
    Ok(())
}

#[tokio::test]
async fn mobile_cached_roots_block_late_exclusions_and_project_moves() -> TestResult {
    let home = Home::new()?;
    let project = home.0.join("project");
    let other = home.0.join("other");
    for root in [&project, &other] {
        fs::create_dir(root)?;
        fs::write(root.join("data"), b"data")?;
    }
    let (files, shell) = home.service(&project).await?;
    files.handle_request(read(&project, "data")).await?;
    fs::create_dir(project.join("later"))?;
    fs::write(project.join("later/data"), b"private")?;
    assert!(
        files
            .handle_request(read(&project, "later/data"))
            .await
            .is_err()
    );
    fs::rename(project.join("later"), project.join("public"))?;
    files.handle_request(read(&project, "public/data")).await?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(project.join("public"), project.join("later"))?;
        assert!(
            files
                .handle_request(read(&project, "public/data"))
                .await
                .is_err()
        );
    }
    shell
        .mutate_project(&json!({"type":"project.update","projectId":"p","workspaceRoot":other}))?;
    assert!(files.handle_request(read(&project, "data")).await.is_err());
    files.handle_request(read(&other, "data")).await?;
    fs::rename(&other, home.0.join("removed"))?;
    assert!(files.handle_request(read(&other, "data")).await.is_err());
    Ok(())
}

#[tokio::test]
async fn mobile_cached_worktree_requires_live_registration_without_listing_roots() -> TestResult {
    let home = Home::new()?;
    let project = home.0.join("project");
    let registration = project.join(".git/worktrees/feature");
    let checkout = home.0.join("worktrees").join("project").join("feature");
    fs::create_dir_all(&checkout)?;
    fs::create_dir_all(&registration)?;
    fs::write(checkout.join("data"), b"data")?;
    fs::write(
        checkout.join(".git"),
        format!("gitdir: {}", registration.display()),
    )?;
    fs::write(registration.join("commondir"), "../..")?;
    fs::write(
        registration.join("gitdir"),
        checkout.join(".git").display().to_string(),
    )?;
    let (files, _shell) = home.service(&project).await?;
    let snapshot = files.config_snapshot();
    files.handle_request(read(&checkout, "data")).await?;
    files.open_asset(&checkout.join("data"))?;
    let revision = open_regular_nofollow(&checkout.join("data"))?.1.revision();
    let mut removed = None;
    let result = files.read_chunk_with_hook(
        checkout.to_str(),
        Some("data"),
        0,
        2,
        &revision,
        Some(|_: &Path| {
            removed = Some(fs::remove_file(registration.join("gitdir")));
        }),
    );
    removed.ok_or("read hook did not run")??;
    assert!(result.is_err());
    assert!(files.handle_request(read(&checkout, "data")).await.is_err());
    assert!(files.open_asset(&checkout.join("data")).is_err());
    assert!(Arc::ptr_eq(&snapshot, &files.config_snapshot()));
    Ok(())
}
