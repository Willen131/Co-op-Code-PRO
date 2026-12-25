use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
};

const PLAYBOOK: &str = include_str!("../../../../../.github/triage/PLAYBOOK.md");

fn client(input: &Value) -> Result<String> {
    let client = input["client"]
        .as_object()
        .ok_or_else(|| bad("Expected client information."))?;
    let mut words = Vec::new();
    for (name, prefix) in [
        ("label", ""),
        ("appVersion", "version "),
        ("os", "on "),
        ("browser", "in "),
    ] {
        if let Some(value) = client.get(name) {
            let text = value
                .as_str()
                .filter(|s| {
                    !s.trim().is_empty() && s.len() <= 200 && !s.chars().any(char::is_control)
                })
                .ok_or_else(|| bad("Invalid client description."))?;
            words.push(format!("{prefix}{text}"));
        } else if name == "label" {
            words.push("an unknown client".into());
        }
    }
    if input["client"]["webDeployment"] == "hosted" {
        words.push("(hosted web)".into());
    }
    Ok(words.join(" "))
}

fn url(path: &Path) -> String {
    let mut encoded = String::new();
    for b in path.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*';,/:@".contains(&b) {
            encoded.push(char::from(b));
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    encoded
}

fn folder(home: &Path, name: &str) -> Result<PathBuf> {
    let root = home.join(name);
    fs::create_dir_all(&root).map_err(|_| fail())?;
    if root.canonicalize().map_err(|_| fail())?
        != home.canonicalize().map_err(|_| fail())?.join(name)
    {
        return Err(fail());
    }
    Ok(root)
}

async fn source(home: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let repo = exe.ancestors().find(|p| {
        p.join(".git").exists() && p.join("core/bins/coop-server/Cargo.toml").is_file()
    })?;
    let commit = crate::scheduled::worktree::git(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .ok()?;
    let commit = commit.trim();
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let parent = folder(home, "source").ok()?;
    let target = parent.join(commit);
    if target.is_dir() {
        if target.canonicalize().ok()? != parent.canonicalize().ok()?.join(commit) {
            return None;
        }
        let head =
            crate::scheduled::worktree::git(&target, &["rev-parse", "--verify", "HEAD^{commit}"])
                .await
                .ok()?;
        return (head.trim() == commit).then_some(target);
    }
    let staging = folder(home, "source-staging")
        .ok()?
        .join(crate::random_hex(12));
    let dest = target.clone();
    let repo = repo.to_owned();
    let commit = commit.to_owned();
    tokio::spawn(async move {
        let Ok(()) = fs::create_dir(&staging) else {
            return;
        };
        let result = async {
            let args = ["init", "--quiet", "--template="];
            crate::scheduled::worktree::git(&staging, &args)
                .await
                .ok()?;
            let repo = repo.to_str()?;
            crate::scheduled::worktree::git(&staging, &["remote", "add", "origin", repo])
                .await
                .ok()?;
            crate::scheduled::worktree::git(
                &staging,
                &["fetch", "--depth", "1", "--no-tags", "origin", &commit],
            )
            .await
            .ok()?;
            crate::scheduled::worktree::git(
                &staging,
                &["checkout", "--detach", "--quiet", &commit],
            )
            .await
            .ok()?;
            fs::rename(&staging, &dest).ok()
        }
        .await;
        if result.is_none() {
            let _ = fs::remove_dir_all(staging);
        }
    });
    Some(target)
}

pub(super) async fn prepare(home: &Path, input: &Value) -> Result<Value> {
    let client = client(input)?;
    let checkout = source(home).await;
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || write(&home, &client, checkout))
        .await
        .map_err(|_| fail())?
}

pub(super) fn write(home: &Path, client: &str, checkout: Option<PathBuf>) -> Result<Value> {
    let state = folder(home, "userdata")?;
    let now = crate::auth_schema::format_unix_secs_rfc3339(crate::unix_now_secs());
    let dir = folder(&state, "triage")?.join(format!(
        "{}-{}",
        now.replace(':', "-"),
        crate::random_hex(8)
    ));
    fs::create_dir(&dir).map_err(|_| fail())?;
    let context = dir.join("context.md");
    let playbook = dir.join("triage-playbook.md");
    let source = checkout
        .map(|path| format!("Source checkout (may still be cloning) {}", path.display()))
        .unwrap_or_else(|| "A local source checkout was unavailable.".into());
    let report = format!(
        "# Co-op Code local triage\n\nGenerated {now}\n\n- Client {client}\n- Host {} {}\n- Server {} running with PID {}\n- State directory {}\n- Database {}\n- Settings {}\n- Logs {}\n- {source}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        state.display(),
        state.join("statev2.sqlite").display(),
        state.join("settings.json").display(),
        state.join("logs").display()
    );
    fs::write(&context, report).map_err(|_| fail())?;
    fs::write(&playbook,format!("A Co-op Code user started this session from the app. Read the local triage context in the following file.\n\n    {}\n\nIf the user has already described the problem, begin there.\n\n---\n\n{PLAYBOOK}",context.display())).map_err(|_|fail())?;
    Ok(json!({"prompt":format!("Read [triage-playbook.md]({}) and follow it. ",url(&playbook))}))
}
