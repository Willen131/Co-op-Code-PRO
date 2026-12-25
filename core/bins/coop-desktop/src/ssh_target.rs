//! SSH process ownership stays with the desktop. A destination is never accepted as a ready tunnel.
use super::*;
use crate::remote_push::SshTarget;
use std::{collections::HashMap, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout},
    sync::oneshot,
    time::timeout,
};

#[path = "ssh_target/http.rs"]
mod http;
#[path = "ssh_target/prompt.rs"]
mod prompt;
#[path = "ssh_target/forward.rs"]
mod forward;
#[cfg(test)]
#[path = "ssh_target/tests.rs"]
mod tests;

type Response = Result<Value, String>;
type Key = (String, Option<u16>);
const READY: &str = "coop-ssh-ready";
// Pairing requests arrive on stdin. No user-supplied string becomes part of the remote script.
const REMOTE: &str = r#"printf 'coop-ssh-ready\n'; while IFS= read -r command; do
  case "$command" in
    pair) coop-code auth pairing create --base-dir "$HOME/.coop-code" --json || exit 1 ;;
    *) exit 0 ;;
  esac
done"#;

#[derive(Default)]
pub(super) struct SshTunnels {
    active: tokio::sync::Mutex<HashMap<Key, Tunnel>>,
    prompts: Mutex<HashMap<String, oneshot::Sender<Option<String>>>>,
}

struct Tunnel {
    environment: String,
    target: SshTarget,
    forwards: HashMap<u16,Tunnel>,
    child: Child,
    output: BufReader<ChildStdout>,
    port: u16,
}

fn unpack_ssh_target(channel: &str, payload: &Value) -> Result<SshTarget, IpcError> {
    let bad = || IpcError::InvalidPayload {
        channel: channel.into(),
        reason: "Invalid SSH target.".into(),
    };
    let target = payload.get("target").unwrap_or(payload);
    if !target.is_object()
        || target.get("identityFile").is_some()
        || target.get("identity_file").is_some()
    {
        return Err(bad());
    }
    let token = |key: &str| -> Result<Option<String>, IpcError> {
        match target.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if key == "alias" && s.is_empty() => Ok(None),
            Some(Value::String(s))
                if !s.is_empty()
                    && !s.starts_with('-')
                    && s.bytes()
                        .all(|v| v.is_ascii_alphanumeric() || b"._-:".contains(&v)) =>
            {
                Ok(Some(s.clone()))
            }
            _ => Err(bad()),
        }
    };
    let host = token("alias")?
        .or(token("hostname")?)
        .or(token("host")?)
        .ok_or_else(bad)?;
    let user = token("username")?.or(token("user")?);
    let port = match target.get("port") {
        None | Some(Value::Null) => None,
        Some(p) => Some(
            p.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .filter(|v| *v != 0)
                .ok_or_else(bad)?,
        ),
    };
    Ok(SshTarget {
        host,
        user,
        port,
        identity_file: None,
    })
}

pub(super) async fn reap_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let _ = child.kill().await;
    let _ = timeout(Duration::from_secs(2), child.wait()).await;
}

async fn shutdown_tunnel(tunnel: &mut Tunnel) {
    for (_, mut forward) in tunnel.forwards.drain() {
        reap_child(&mut forward.child).await;
    }
    tunnel.child.stdin.take();
    if matches!(tunnel.child.try_wait(), Ok(Some(_))) {
        return;
    }
    if timeout(Duration::from_secs(2), tunnel.child.wait()).await.is_err() {
        reap_child(&mut tunnel.child).await;
    }
}

impl Tunnel {
    async fn line(output: &mut BufReader<ChildStdout>) -> Result<String, String> {
        let mut value = String::new();
        output
            .take(64 * 1024)
            .read_line(&mut value)
            .await
            .map_err(|_| "SSH response unavailable.")?;
        if !value.ends_with('\n') {
            return Err("Missing or oversized SSH response.".into());
        }
        Ok(value.trim_end().to_owned())
    }
    async fn open(
        program: &Path,
        target: &SshTarget,
        host: &LiveDesktopHostPort,
        remote: Option<u16>,
    ) -> Result<Self, String> {
        let destination = target.destination().map_err(|_| "Invalid destination.")?;
        let port = std::net::TcpListener::bind(("127.0.0.1", remote.unwrap_or(0)))
            .or_else(|_|std::net::TcpListener::bind(("127.0.0.1",0)))
            .and_then(|s| s.local_addr())
            .map_err(|_| "No SSH loopback port available.")?
            .port();
        let mut cmd = coop_process_guard::silent_tokio_command(program);
        cmd.args([
            "-T",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=15",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "NumberOfPasswordPrompts=1",
            "-L",
            &format!("127.0.0.1:{port}:127.0.0.1:{}",remote.unwrap_or(3773)),
        ]);
        if let Some(p) = target.port {
            cmd.arg("-p").arg(p.to_string());
        }
        let mut ask = prompt::Askpass::prepare(&mut cmd)?;
        cmd.arg(&destination)
            .arg(REMOTE)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|_| "Cannot launch SSH client.")?;
        let mut output = BufReader::new(child.stdout.take().ok_or("SSH output unavailable.")?);
        let ready = async {
            for _ in 0..32 {
                match Self::line(&mut output).await {
                    Ok(line) if line == READY => return Ok(()),
                    Ok(_) => continue,
                    _ => break,
                }
            }
            Err(String::from("SSH login or port forwarding failed."))
        };
        let handshake = timeout(Duration::from_secs(210), async {
            tokio::select! {
                outcome=ready=>outcome,
                outcome=ask.serve(host,target)=>outcome,
            }
        })
        .await
        .unwrap_or_else(|_| Err("SSH connection timed out.".into()));
        if let Err(reason) = handshake {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(reason);
        }
        let mut tunnel = Self {
            environment:String::new(),target:target.clone(),forwards:HashMap::new(),
            child,
            output,
            port,
        };
        if remote.is_none() && let Err(reason) = tunnel.check().await {
            reap_child(&mut tunnel.child).await;
            return Err(reason);
        }
        Ok(tunnel)
    }
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }
    async fn check(&mut self) -> Result<(), String> {
        if !matches!(self.child.try_wait(), Ok(None)) {
            return Err("SSH session closed.".into());
        }
        let descriptor=http::request(
            FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL,
            &json!({"httpBaseUrl":self.base()}),
        )
        .await?;
        let id=descriptor["environmentId"].as_str().ok_or("Missing SSH environment ID.")?;
        if !self.environment.is_empty() && self.environment!=id {return Err("SSH environment changed.".into());}
        self.environment=id.into();
        Ok(())
    }
    async fn pair(&mut self) -> Response {
        let failure = "Remote pairing failed.";
        self.child
            .stdin
            .as_mut()
            .ok_or(failure)?
            .write_all(b"pair\n")
            .await
            .map_err(|_| failure)?;
        let line = Self::line(&mut self.output).await.map_err(|_| failure)?;
        let reply = serde_json::from_str::<Value>(&line).map_err(|_| failure)?;
        let credential = reply["credential"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or(failure)?;
        Ok(json!(credential))
    }
}

impl LiveDesktopHostPort {
    async fn tunnel(&self, program: &Path, channel: &str, p: &Value) -> Response {
        if matches!(channel,PORT_FORWARD_START_CHANNEL|PORT_FORWARD_STOP_CHANNEL|PORT_FORWARD_LIST_CHANNEL|PORT_FORWARD_SHARES_LOOPBACK_CHANNEL){return self.forward(program,channel,p).await;}
        let target = unpack_ssh_target(channel, p).map_err(|e| e.to_string())?;
        let key = (
            target
                .destination()
                .map_err(|_| "Invalid SSH destination.")?,
            target.port,
        );
        if channel == DISCONNECT_SSH_ENVIRONMENT_CHANNEL {
            let removed = self.ssh.active.lock().await.remove(&key);
            if let Some(mut tunnel) = removed {
                let had_forwards = !tunnel.forwards.is_empty();
                shutdown_tunnel(&mut tunnel).await;
                if had_forwards {
                    self.emit_forward_snapshot().await?;
                }
            }
            return Ok(Value::Null);
        }
        let issue = p["options"]
            .get("issuePairingToken")
            .map(|v| v.as_bool().ok_or("Invalid pairing option."))
            .transpose()?
            .unwrap_or(false);
        let existing = self.ssh.active.lock().await.remove(&key);
        let mut tunnel = match existing {
            Some(mut current) => {
                if current.check().await.is_ok() {
                    current
                } else {
                    let had_forwards = !current.forwards.is_empty();
                    shutdown_tunnel(&mut current).await;
                    if had_forwards {
                        let _ = self.emit_forward_snapshot().await;
                    }
                    Tunnel::open(program, &target, self, None).await?
                }
            }
            None => Tunnel::open(program, &target, self, None).await?,
        };
        let credential = if issue {
            match timeout(Duration::from_secs(15), tunnel.pair()).await {
                Ok(Ok(cred)) => cred,
                Ok(Err(err)) => {
                    shutdown_tunnel(&mut tunnel).await;
                    return Err(err);
                }
                Err(_) => {
                    shutdown_tunnel(&mut tunnel).await;
                    return Err("SSH pairing timed out.".into());
                }
            }
        } else {
            Value::Null
        };
        let raw = p.get("target").unwrap_or(p);
        let result = json!({"target":{"alias":raw["alias"].as_str().unwrap_or_default(),"hostname":raw["hostname"].as_str().unwrap_or(&target.host),
            "username":target.user,"port":target.port},"httpBaseUrl":tunnel.base(),"wsBaseUrl":format!("ws://127.0.0.1:{}/",tunnel.port),
            "remotePort":3773,"remoteServerKind":"external","pairingToken":credential});
        let displaced = self.ssh.active.lock().await.insert(key, tunnel);
        if let Some(mut old) = displaced {
            shutdown_tunnel(&mut old).await;
        }
        Ok(result)
    }

    pub(super) fn ssh_ipc(&self, channel: &str, p: &Value) -> Result<Value, IpcError> {
        let fail = |message: String| IpcError::Host {
            channel: channel.into(),
            message,
        };
        if channel == RESOLVE_SSH_PASSWORD_PROMPT_CHANNEL {
            return self.ssh.resolve(p).map_err(fail);
        }
        static RUNTIME: std::sync::OnceLock<Result<tokio::runtime::Runtime, String>> =
            std::sync::OnceLock::new();
        let rt = RUNTIME
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .map_err(|_| "SSH worker unavailable.".into())
            })
            .as_ref()
            .map_err(|e| fail(e.clone()))?;
        let result = rt.block_on(async {
            match channel {
                ENSURE_SSH_ENVIRONMENT_CHANNEL | DISCONNECT_SSH_ENVIRONMENT_CHANNEL | PORT_FORWARD_START_CHANNEL | PORT_FORWARD_STOP_CHANNEL | PORT_FORWARD_LIST_CHANNEL | PORT_FORWARD_SHARES_LOOPBACK_CHANNEL => {
                    let program = if cfg!(windows) {
                        PathBuf::from(
                            std::env::var_os("SystemRoot")
                                .ok_or("System directory unavailable.")?,
                        )
                        .join("System32/OpenSSH/ssh.exe")
                    } else {
                        PathBuf::from("/usr/bin/ssh")
                    };
                    self.tunnel(&program, channel, p).await
                }
                _ => http::request(channel, p).await,
            }
        });
        match result {
            Err(e) if e == SSH_PASSWORD_PROMPT_CANCELLED_RESULT => {
                Ok(json!({"type":e,"message":"SSH authentication cancelled."}))
            }
            other => other.map_err(fail),
        }
    }
}

pub fn ssh_askpass() -> Option<std::process::ExitCode> {
    prompt::run_helper()
}
