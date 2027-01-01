use super::*;
use coop_sqlite::SqliteKernel;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn diff_is_bound_to_the_active_project_before_account_lookup() -> TestResult {
    let home = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp/rc-forge")
        .join(crate::random_hex(12));
    std::fs::create_dir_all(&home)?;
    let root = home.canonicalize()?;
    let mut init = coop_process_guard::silent_tokio_command("git");
    assert!(
        init.args(["init", "-q"])
            .arg(&root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .status()
            .await?
            .success()
    );
    std::fs::write(
        root.join(".git/config"),
        "[remote \"origin\"]\nurl = git@gitlab.com:group/sub/project.git\n",
    )?;
    let db = SqliteKernel::open(&root.join("state.sqlite"))?;
    db.submit_write(move |tx| {
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
            VALUES('p','project',?1,'[]','now','now')",[root.to_string_lossy().as_ref()])?;
        Ok(())
    })?;
    let valid =
        json!({"projectId":"p","repository":"group/sub/project","host":"gitlab.com","number":7});
    for (key, value) in [
        ("repository", json!("other/sub/project")),
        ("host", json!("bitbucket.org")),
        ("number", json!(0)),
        ("expectedAccountId", json!("other")),
        ("projectId", json!("missing")),
        ("commit", json!("../../escape")),
        ("path", json!("../config")),
        ("cursor", json!("0")),
    ] {
        let mut body = valid.clone();
        body[key] = value;
        assert!(
            matches!(
                pull_diff(&db, &body).await,
                Err(GatewayError::BadRequest { .. })
            ),
            "{key}"
        );
    }
    std::fs::write(
        home.join(".git/config"),
        "[remote \"origin\"]\nurl = git@github.com:group/project.git\n",
    )?;
    for host in [Some("github.com"), None] {
        let mut wrong = json!({"projectId":"p","repository":"other/project","number":7});
        if let Some(host) = host {
            wrong["host"] = json!(host);
        }
        assert!(matches!(
            pull_diff(&db, &wrong).await,
            Err(GatewayError::BadRequest { .. })
        ));
    }
    db.submit_write(|tx| {
        tx.execute("UPDATE projection_projects SET archived_at='now'", [])?;
        Ok(())
    })?;
    assert!(matches!(
        pull_diff(&db, &valid).await,
        Err(GatewayError::BadRequest { .. })
    ));
    Ok(())
}
