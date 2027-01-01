use super::*;
use std::{fs, process::Stdio};
use tokio::{io::AsyncReadExt, process::Command};

pub(super) async fn source(p: &Value, db: &Arc<SqliteKernel>) -> RpcResult<(String, Value, bool)> {
    let protocol = p["protocol"].as_str().unwrap_or("auto");
    if !matches!(protocol, "auto" | "ssh" | "https") {
        return Err(bad("invalid clone protocol"));
    }
    if p.get("remoteUrl").is_some() {
        let remote = required(p, "remoteUrl")?;
        if remote.chars().any(char::is_control) {
            return Err(bad("invalid clone URL"));
        }
        if Path::new(remote).is_absolute() {
            let workspace = git::authorize(db, Path::new(remote)).await?;
            let path = workspace
                .repo
                .filter(|dir| dir == &workspace.cwd)
                .ok_or_else(denied)?;
            return Ok((git::display(&path), Value::Null, true));
        }
        let parsed = reqwest::Url::parse(remote).map_err(|_| bad("invalid clone URL"))?;
        if !matches!(parsed.scheme(), "https" | "ssh")
            || parsed.host_str().is_none()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !(parsed.username().is_empty()
                || parsed.scheme() == "ssh" && parsed.username() == "git")
            || parsed.path() == "/"
        {
            return Err(bad("unsupported clone URL or embedded credentials"));
        }
        return Ok((parsed.to_string(), Value::Null, false));
    }
    let provider = p["provider"].as_str().unwrap_or("github");
    let host = match provider {
        "github" => "github.com",
        "gitlab" => "gitlab.com",
        _ => return Err(bad("unsupported source host")),
    };
    let name = required(p, "repository")?;
    let parts = name.split('/').collect::<Vec<_>>();
    if parts.len() < 2
        || (provider == "github" && parts.len() != 2)
        || parts.iter().any(|v| {
            v.is_empty()
                || v.starts_with(['.', '-'])
                || !v
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
    {
        return Err(bad("invalid repository"));
    }
    let url = format!("https://{host}/{name}");
    let ssh = format!("git@{host}:{name}.git");
    let remote = if protocol == "ssh" {
        ssh.clone()
    } else {
        format!("{url}.git")
    };
    Ok((
        remote,
        json!({"provider":provider,"nameWithOwner":name,"url":url,"sshUrl":ssh}),
        false,
    ))
}

pub(super) fn destination(path: &Path) -> RpcResult<PathBuf> {
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(denied)?;
    if name.eq_ignore_ascii_case(".git")
        || name.contains([':', '/', '\\'])
        || name.ends_with(['.', ' '])
        || coop_primitives::is_windows_reserved_device_name(name)
    {
        return Err(denied());
    }
    let parent = path.parent().ok_or_else(denied)?;
    let real = git::checked_directory(parent)?.join(name);
    if Path::new(&git::display(path)) != Path::new(&git::display(&real)) {
        return Err(denied());
    }
    match path.symlink_metadata() {
        Ok(meta)
            if meta.is_dir()
                && path.canonicalize().ok().as_ref() == Some(&real)
                && fs::read_dir(&real).map_err(|_| denied())?.next().is_none() => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(bad("clone destination must be empty")),
    }
    Ok(real)
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        if self.0.canonicalize().ok().as_ref() == Some(&self.0) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn progress(jobs: &Jobs, id: &str, line: &[u8]) {
    let text = String::from_utf8_lossy(line);
    let stage = if text.contains("Counting objects") || text.contains("Enumerating objects") {
        "counting"
    } else if text.contains("Receiving objects") {
        "receiving"
    } else if text.contains("Resolving deltas") {
        "resolving"
    } else if text.contains("Updating files") || text.contains("Checking out") {
        "checkout"
    } else {
        return;
    };
    let percent = text
        .split_once('%')
        .and_then(|(head, _)| head.split_whitespace().last()?.parse::<u8>().ok())
        .filter(|n| *n <= 100);
    let mut registry = jobs.0.lock();
    if let Some(task) = registry.tasks.get_mut(id) {
        let s = &mut task.snapshot;
        if s["stage"] == stage && s["percent"] == json!(percent) && s["stalled"] != true {
            return;
        }
        s["stage"] = json!(stage);
        s["percent"] = json!(percent);
        s["stalled"] = json!(false);
        registry.notify(id);
    }
}

fn still_owned(shell: &ShellStore, id: &str, path: &Path) -> RpcResult<()> {
    let cwd = git::display(path);
    if !shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM projection_projects
        WHERE project_id=?1 AND workspace_root=?2 AND deleted_at IS NULL)",
                (id, &cwd),
                |r| r.get::<_, bool>(0),
            )?)
        })
        .map_err(|_| unavailable())?
    {
        return Err(denied());
    }
    destination(path)?;
    Ok(())
}

pub(super) async fn execute(
    jobs: &Jobs,
    id: &str,
    task: &Task,
    shell: &Arc<ShellStore>,
) -> RpcResult<()> {
    let dest = &task.destination;
    still_owned(shell, id, dest)?;
    let parent = dest.parent().ok_or_else(denied)?;
    if task.local {
        let workspace = git::authorize(shell.sqlite(), Path::new(&task.remote)).await?;
        if workspace.repo.as_ref() != Some(&workspace.cwd) || dest.starts_with(&workspace.cwd) {
            return Err(denied());
        }
    }
    let _permit = tokio::select! {_=task.stop.cancelled()=>return Err(unavailable()),p=git::LIMIT.acquire()=>p.map_err(|_| unavailable())?};
    let stage = parent.join(format!(".coop-clone-{}", crate::auth::random_hex(16)));
    fs::create_dir(&stage).map_err(|_| unavailable())?;
    let stage = Stage(stage);
    let mut cmd = Command::new("git");
    cmd.current_dir(&stage.0)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.ext.allow=never",
            "clone",
            "--template=",
            "--progress",
            "--no-local",
            "--no-recurse-submodules",
            "--",
            &task.remote,
            ".",
        ])
        .env(
            "GIT_ALLOW_PROTOCOL",
            if task.local { "file" } else { "https:ssh" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GCM_INTERACTIVE", "never")
        .env("LC_ALL", "C")
        .env("GIT_CEILING_DIRECTORIES", parent)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
    ] {
        cmd.env_remove(key);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = cmd.spawn().map_err(|_| unavailable())?;
    let mut stderr = child.stderr.take().ok_or_else(unavailable)?;
    let mut buf = [0; 2048];
    let mut line = Vec::new();
    let mut eof = false;
    loop {
        tokio::select! {
            _=task.stop.cancelled()=>{let _=child.kill().await;return Err(unavailable());}
            status=child.wait()=>{if !status.map_err(|_|unavailable())?.success(){return Err(unavailable());}break;}
            len=stderr.read(&mut buf),if !eof=>{
                let len=len.map_err(|_|unavailable())?;
                eof=len==0;
                for b in &buf[..len] {
                    if matches!(*b,b'\r'|b'\n'){progress(jobs,id,&line);line.clear();}
                    else if line.len()<512 {line.push(*b);}
                }
            }
            _=tokio::time::sleep(Duration::from_secs(15))=>{
                let mut reg=jobs.0.lock();
                if let Some(t)=reg.tasks.get_mut(id) && t.snapshot["stalled"]!=true{
                    t.snapshot["stalled"]=json!(true);
                    reg.notify(id);
                }
            }
        }
    }
    still_owned(shell, id, dest)?;
    if task.stop.is_cancelled() {
        return Err(unavailable());
    }
    if !stage.0.join(".git").is_dir() || stage.0.canonicalize().ok().as_ref() != Some(&stage.0) {
        return Err(denied());
    }
    fs::remove_dir(dest).map_err(|_| unavailable())?;
    fs::rename(&stage.0, dest).map_err(|_| unavailable())?;
    let _ = CHANGES.send(dest.clone());
    Ok(())
}
