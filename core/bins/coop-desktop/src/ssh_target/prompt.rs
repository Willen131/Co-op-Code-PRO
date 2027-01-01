//! One SSH process owns a single-use local pipe. Only the opaque channel name reaches its environment.
use super::*;
#[cfg(windows)]
use tokio::io::AsyncReadExt;
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

#[cfg(windows)]
const HELPER: &str = "COOP_CODE_SSH_ASKPASS_CHANNEL";
#[cfg(windows)]
const TIMEOUT: Duration = Duration::from_secs(180);

pub(super) struct Askpass {
    #[cfg(windows)]
    pipe: NamedPipeServer,
    #[cfg(windows)]
    proof: [u8; 32],
}

#[cfg(windows)]
struct Pending<'a> {
    host: &'a LiveDesktopHostPort,
    id: String,
}

#[cfg(windows)]
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.host.ssh.prompts.lock().remove(&self.id);
        let _ = self
            .host
            .emit_event(SSH_PASSWORD_PROMPT_SETTLED_CHANNEL, &json!(self.id));
    }
}

impl SshTunnels {
    pub(super) fn resolve(&self, p: &Value) -> Response {
        let id = p["requestId"].as_str().ok_or("Missing SSH prompt ID.")?;
        let password = match p.get("password") {
            Some(Value::Null) => None,
            Some(Value::String(s)) if s.len() <= 4096 && !s.contains(['\r', '\n', '\0']) => {
                Some(s.clone())
            }
            _ => return Err("Invalid SSH prompt response.".into()),
        };
        let sender = self
            .prompts
            .lock()
            .remove(id)
            .ok_or("Expired SSH prompt.")?;
        sender.send(password).map_err(|_| "Expired SSH prompt.")?;
        Ok(Value::Null)
    }
}

#[cfg(windows)]
fn pipe_name(id: &str) -> String {
    format!(r"\\.\pipe\coop-askpass-{id}")
}

impl Askpass {
    pub(super) fn prepare(cmd: &mut tokio::process::Command) -> Result<Self, String> {
        #[cfg(windows)]
        {
            const BAD: &str = "Cannot prepare SSH password prompt.";
            let id = format!("{:032x}", rand::random::<u128>());
            let proof = format!("{:032x}", rand::random::<u128>());
            let pipe = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .max_instances(1)
                .create(pipe_name(&id))
                .map_err(|_| BAD)?;
            cmd.env("SSH_ASKPASS_REQUIRE", "force")
                .env("SSH_ASKPASS", std::env::current_exe().map_err(|_| BAD)?)
                .env(HELPER, format!("{id}{proof}"));
            Ok(Self {
                pipe,
                proof: proof.as_bytes().try_into().map_err(|_| BAD)?,
            })
        }
        #[cfg(not(windows))]
        {
            cmd.arg("-o").arg("BatchMode=yes");
            Ok(Self {})
        }
    }

    pub(super) async fn serve(
        &mut self,
        host: &LiveDesktopHostPort,
        target: &SshTarget,
    ) -> Result<(), String> {
        #[cfg(windows)]
        {
            let failure = "SSH password pipe unavailable.";
            self.pipe.connect().await.map_err(|_| failure)?;
            let mut proof = [0u8; 32];
            self.pipe
                .read_exact(&mut proof)
                .await
                .map_err(|_| failure)?;
            if proof != self.proof {
                return Err(failure.into());
            }
            let password = Self::prompt(host, target).await?;
            self.pipe
                .write_u32_le(password.len() as u32)
                .await
                .map_err(|_| failure)?;
            self.pipe
                .write_all(password.as_bytes())
                .await
                .map_err(|_| failure)?;
            self.pipe.flush().await.map_err(|_| failure)?;
        }
        #[cfg(not(windows))]
        let _ = (host, target);
        std::future::pending().await
    }

    #[cfg(windows)]
    pub(super) async fn prompt(
        host: &LiveDesktopHostPort,
        target: &SshTarget,
    ) -> Result<String, String> {
        if host.outbound_tx.lock().is_none() {
            return Err("SSH prompt unavailable.".into());
        }
        let expires: String = rusqlite::Connection::open_in_memory()
            .and_then(|db| {
                db.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+180 seconds')",
                    [],
                    |r| r.get(0),
                )
            })
            .map_err(|_| "Cannot create SSH prompt.")?;
        let pending = Pending {
            host,
            id: format!("{:032x}", rand::random::<u128>()),
        };
        let (send, recv) = oneshot::channel();
        host.ssh.prompts.lock().insert(pending.id.clone(), send);
        host.emit_event(
            SSH_PASSWORD_PROMPT_CHANNEL,
            &json!({"requestId":pending.id,"destination":target.host,
            "username":target.user,"prompt":"SSH password","expiresAt":expires}),
        )
        .map_err(|_| "SSH prompt unavailable.")?;
        timeout(TIMEOUT, recv)
            .await
            .map_err(|_| "SSH authentication timed out.")?
            .map_err(|_| "SSH prompt unavailable.")?
            .ok_or_else(|| SSH_PASSWORD_PROMPT_CANCELLED_RESULT.into())
    }
}

#[cfg(windows)]
pub(super) fn run_helper() -> Option<std::process::ExitCode> {
    use std::fs::OpenOptions;
    use std::io::{IsTerminal, Read, Write};
    let channel = std::env::var(HELPER).ok()?;
    let action = || -> std::io::Result<()> {
        if channel.len() != 64
            || !channel.bytes().all(|b| b.is_ascii_hexdigit())
            || std::io::stdout().is_terminal()
            || std::env::var("SSH_ASKPASS_REQUIRE").as_deref() != Ok("force")
        {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let mut pipe = OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name(&channel[..32]))?;
        pipe.write_all(&channel.as_bytes()[32..])?;
        let mut size = [0u8; 4];
        pipe.read_exact(&mut size)?;
        let count = u32::from_le_bytes(size) as usize;
        if count > 4096 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let mut response = vec![0u8; count + 1];
        pipe.read_exact(&mut response[..count])?;
        response[count] = b'\n';
        let result = std::io::stdout().lock().write_all(&response);
        response.fill(0);
        result
    };
    Some(if action().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}

#[cfg(not(windows))]
pub(super) fn run_helper() -> Option<std::process::ExitCode> {
    None
}
