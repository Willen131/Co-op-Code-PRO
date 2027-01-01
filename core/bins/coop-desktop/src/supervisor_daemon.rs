//! Windows detached desktop backend. A live local pipe is the host lease.
//! EOF releases that lease. Only the authenticated holder can request Quit.
#[path = "supervisor_identity.rs"]
mod identity;
#[path = "supervisor_image.rs"]
mod image;
#[cfg(test)]
#[path = "supervisor_daemon_tests.rs"]
mod tests;

use std::{
    fs, io,
    net::SocketAddr,
    os::windows::io::AsRawHandle,
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    process::{Child, Command},
};
use windows_sys::Win32::System::{
    Pipes::GetNamedPipeServerProcessId,
    Threading::{CREATE_BREAKAWAY_FROM_JOB, DETACHED_PROCESS},
};

use super::{
    BackendSupervisor, SERVER_RUNTIME_JSON_FILE, ServerStartedInfo, SpawnSpec, SupervisorConfig,
    SupervisorError, compute_desktop_bootstrap_token, generate_random_hex, io_err, now_unix_secs,
    probe_http_readiness, supervisor_policy::compute_hmac_hex,
};
use crate::shutdown::ShutdownCoordinator;
use identity::{Identity, Process, Record};
pub(super) use image::Image;

fn failed(reason: &str) -> SupervisorError {
    SupervisorError::ReadinessFailed {
        reason: reason.into(),
    }
}

fn capability(secret: &str, scope: &str) -> Result<String, SupervisorError> {
    compute_hmac_hex(
        secret.as_bytes(),
        format!("coop-desktop-lease-v1:{scope}").as_bytes(),
    )
}

async fn attach(
    process: &Process,
    secret: &str,
    scope: &str,
) -> Result<NamedPipeClient, SupervisorError> {
    let key = capability(secret, scope)?;
    let open = async {
        let path = format!(r"\\.\pipe\coop-desktop-lease-{}", process.pid);
        // A just-crashed host can still be in DisconnectNamedPipe. Bound
        // retries to attachment only. A live host retains its exclusive lease.
        let mut backoff = [10, 30, 90, 270].into_iter();
        let mut pipe = loop {
            match ClientOptions::new().open(&path) {
                Err(e) if e.raw_os_error() == Some(231) => {
                    let Some(ms) = backoff.next() else {
                        return Err(e);
                    };
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                result => break result?,
            }
        };
        let mut pid = 0;
        // SAFETY: live named pipe handle and writable DWORD.
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0
            || pid != process.pid
            || process.exited(0)?
        {
            return Err(io::Error::other("invalid lease server process"));
        }
        pipe.write_all(key.as_bytes()).await?;
        if pipe.read_u8().await? != b'A' {
            return Err(io::Error::other("lease rejected"));
        }
        Ok(pipe)
    };
    tokio::time::timeout(Duration::from_secs(3), open)
        .await
        .map_err(|_| failed("desktop lease timeout"))?
        .map_err(|e| io_err("authenticate desktop lease", e))
}

pub(super) struct BackendChild {
    spawned: Option<Child>,
    process: Process,
    image: Image,
    pipe: Option<NamedPipeClient>,
    check_failed: bool,
}

impl BackendChild {
    pub fn spawn(
        spec: SpawnSpec,
        image: Image,
        json: &str,
        secret: &str,
        scope: &str,
    ) -> Result<(Self, String), SupervisorError> {
        let mut payload: serde_json::Value = serde_json::from_str(json)?;
        payload["desktopLease"] = capability(secret, scope)?.into();
        let line = format!("{}\n", serde_json::to_string(&payload)?);
        let mut cmd = Command::new(&image.path);
        cmd.args(spec.args)
            .envs(spec.envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(false);
        if let Some(cwd) = spec.cwd {
            cmd.current_dir(cwd);
        }
        let mut child = cmd
            .creation_flags(DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB)
            .spawn()
            .or_else(|e| {
                if e.raw_os_error() != Some(5) {
                    return Err(e);
                }
                tracing::warn!("outer job denied breakaway, retaining inherited job constraints");
                cmd.creation_flags(DETACHED_PROCESS).spawn()
            })
            .map_err(|e| io_err("spawn detached server", e))?;
        let pid = child.id().ok_or_else(|| failed("no detached server pid"))?;
        let process = Process::inspect(pid, &image).map_err(|e| {
            let _ = child.start_kill();
            io_err("check spawned image", e)
        })?;
        Ok((
            Self {
                spawned: Some(child),
                process,
                image,
                pipe: None,
                check_failed: false,
            },
            line,
        ))
    }

    pub fn pid(&self) -> u32 {
        self.process.pid
    }
    pub fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.spawned.as_mut()?.stdin.take()
    }
    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.spawned.as_mut()?.stdout.take()
    }
    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.spawned.as_mut()?.stderr.take()
    }

    pub async fn wait(&mut self) -> Result<ExitStatus, SupervisorError> {
        use std::os::windows::process::ExitStatusExt;
        if let Some(child) = &mut self.spawned {
            return child
                .wait()
                .await
                .map_err(|e| io_err("wait for desktop server", e));
        }
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| failed("missing desktop lease"))?;
        // A status response can arrive after its deadline. Only EOF or a
        // broken lease implies an adopted server exited.
        while pipe.read_u8().await.is_ok() {}
        Ok(ExitStatus::from_raw(1))
    }

    pub async fn publish(
        &mut self,
        config: &SupervisorConfig,
        scope: &str,
        secret: &str,
        info: &ServerStartedInfo,
        stop: &ShutdownCoordinator,
    ) -> Result<(), SupervisorError> {
        let dir = config.state_dir.join("userdata");
        let path = dir.join(SERVER_RUNTIME_JSON_FILE);
        let pipe = attach(&self.process, secret, scope).await?;
        if !coop_sqlite::owner_lock::is_state_dir_owned(&dir) {
            return Err(failed("detached backend did not take the owner lock"));
        }
        // Bind the version reported by the running binary. A mixed install
        // cannot publish an identity claiming the desktop package version.
        let published: serde_json::Value = serde_json::from_reader(std::io::Read::take(
            fs::File::open(&path).map_err(|e| io_err("read server version", e))?,
            16384,
        ))?;
        if published["pid"] != self.pid()
            || published["mode"] != "desktop"
            || published["port"] != info.bound_port
            || published["serverVersion"] != env!("CARGO_PKG_VERSION")
        {
            return Err(failed(
                "incompatible desktop server version or runtime record",
            ));
        }
        let identity = Identity::new(info, &self.process, &self.image, secret)
            .map_err(|e| io_err("seal desktop identity", e))?;
        let record = identity.sign(&config.state_dir, scope, secret)?;
        let bytes = serde_json::to_vec_pretty(&record)?;
        let tmp = path.with_extension(format!("{}.tmp", generate_random_hex(8)));
        stop.while_running(|| {
            use std::io::Write;
            let mut out = fs::File::create_new(&tmp)?;
            let result = out.write_all(&bytes).and_then(|()| {
                drop(out);
                fs::rename(&tmp, &path)
            });
            if result.is_err() {
                let _ = fs::remove_file(tmp);
            }
            result
        })
        .ok_or_else(|| failed("desktop stopping"))?
        .map_err(|e| io_err("publish desktop identity", e))?;
        self.pipe = Some(pipe);
        self.image.collect_history(&config.state_dir);
        Ok(())
    }

    pub fn quit(&mut self) -> Result<(), SupervisorError> {
        let exited = |ms| {
            self.process
                .exited(ms)
                .map_err(|e| io_err("wait for desktop server", e))
        };
        if exited(0)? {
            return Ok(());
        }
        if let Some(pipe) = &self.pipe {
            let _ = pipe.try_write(b"Q");
            if exited(15000)? {
                return Ok(());
            }
        }
        // Only a child created by this launch can be force-stopped. No OpenProcess
        // by PID during teardown, even when the runtime file is stale or corrupt.
        if let Some(child) = &mut self.spawned {
            child
                .start_kill()
                .map_err(|e| io_err("stop tracked server", e))?;
            if exited(5000)? {
                return Ok(());
            }
        }
        Err(failed(
            "desktop server did not exit within the shutdown budget",
        ))
    }
}

impl BackendSupervisor {
    /// A startup quit carries no confirmation to stop an adopted daemon.
    pub async fn cancel_startup(&mut self) -> Result<(), SupervisorError> {
        if self
            .child
            .as_ref()
            .is_some_and(|child| child.spawned.is_some())
        {
            self.finish_host(None).await?;
        }
        Ok(())
    }

    pub(crate) async fn tray_quit_idle(&mut self) -> bool {
        self.lease_idle_request(b'S').await
    }

    async fn lease_idle_request(&mut self, command: u8) -> bool {
        let Some(child) = self.child.as_mut().filter(|child| !child.check_failed) else {
            return false;
        };
        let Some(pipe) = child.pipe.as_mut() else {
            return false;
        };
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            pipe.write_u8(command).await?;
            pipe.read_u8().await
        })
        .await;
        // No further reads on an out-of-sync request channel. A late idle
        // response must never authorize a subsequent request.
        child.check_failed = !matches!(result, Ok(Ok(b'I' | b'B')));
        matches!(result, Ok(Ok(b'I')))
    }

    pub(crate) async fn finish_host(
        &mut self,
        confirmed_pid: Option<u32>,
    ) -> Result<(), SupervisorError> {
        if confirmed_pid.is_some() && self.child_pid() == confirmed_pid {
            return self.shutdown_async().await;
        }
        // Status may have changed since the tray check. Only the server can
        // commit an idle-only exit. On refusal or timeout, release the lease.
        if !self.lease_idle_request(b'X').await {
            return Ok(());
        }
        if let Some(child) = self.child.take() {
            let stopped = tokio::task::spawn_blocking(move || child.process.exited(15000))
                .await
                .map_err(|_| failed("join idle shutdown"))?
                .map_err(|e| io_err("wait for idle shutdown", e))?;
            if !stopped {
                return Err(failed("idle desktop server did not exit in time"));
            }
        }
        Ok(())
    }

    pub(super) async fn try_adopt(
        &mut self,
        target: &Image,
        shutdown: &ShutdownCoordinator,
    ) -> Result<Option<ServerStartedInfo>, SupervisorError> {
        let home = &self.config.state_dir;
        let dir = home.join("userdata");
        if !coop_sqlite::owner_lock::is_state_dir_owned(&dir) {
            return Ok(None);
        }
        let path = dir.join(SERVER_RUNTIME_JSON_FILE);
        let owned = || SupervisorError::AlreadyOwned { owner: None };
        let file = fs::File::open(&path).map_err(|_| owned())?;
        let record: Record =
            serde_json::from_reader(std::io::Read::take(file, 16384)).map_err(|_| owned())?;
        let secret = record.verify(home, &self.host_scope).ok_or_else(owned)?;
        let id = record.identity;
        let addr = SocketAddr::new(id.host.parse().map_err(|_| owned())?, id.port);
        if !addr.ip().is_loopback()
            || id.host != self.config.host
            || id.port == 0
            || (!self.config.allow_port_fallback
                && self.config.port != 0
                && id.port != self.config.port)
        {
            return Err(owned());
        }
        // A server running before the path migration can have the very same
        // digest as the new copy. Match its actual executable, not just its hash.
        let inspect = |image: Image| {
            let process = Process::inspect(id.pid, &image)?;
            Ok::<_, io::Error>((image, process))
        };
        let (image, process) = target
            .previous(home, &id.binary_sha256)
            .and_then(inspect)
            .or_else(|_| target.legacy(home, &id.binary_sha256).and_then(inspect))
            .map_err(|_| owned())?;
        if !id.matches(&process, &image)
            || !probe_http_readiness(
                addr,
                &secret,
                &generate_random_hex(16),
                Duration::from_secs(5),
            )
            .await?
        {
            return Err(owned());
        }
        let mut pipe = attach(&process, &secret, &self.host_scope).await?;
        if shutdown.is_stopping() || !coop_sqlite::owner_lock::is_state_dir_owned(&dir) {
            return Err(owned());
        }
        if id.binary_sha256 != target.digest || id.server_version != env!("CARGO_PKG_VERSION") {
            pipe.write_all(b"U")
                .await
                .map_err(|e| io_err("request server handoff", e))?;
            let reply = tokio::time::timeout(Duration::from_secs(5), pipe.read_u8()).await;
            if !matches!(reply, Ok(Ok(b'D'))) {
                return Err(failed("previous desktop server is busy or refused upgrade"));
            }
            drop(pipe);
            let exited = tokio::task::spawn_blocking(move || process.exited(30000))
                .await
                .map_err(|_| failed("join server handoff"))?
                .map_err(|e| io_err("server handoff", e))?;
            if !exited || coop_sqlite::owner_lock::is_state_dir_owned(&dir) {
                return Err(failed("previous desktop server still owns the home"));
            }
            return Ok(None);
        }
        self.session_bootstrap_token = compute_desktop_bootstrap_token(&secret, now_unix_secs())?;
        self.bootstrap_secret = secret;
        self.bound_port = Some(id.port);
        self.environment_id = Some(id.environment_id.clone());
        self.heartbeat.reset();
        image.collect_history(home);
        self.child = Some(BackendChild {
            spawned: None,
            process,
            image,
            pipe: Some(pipe),
            check_failed: false,
        });
        Ok(Some(ServerStartedInfo {
            pid: id.pid,
            host: id.host,
            bound_port: id.port,
            environment_id: id.environment_id,
        }))
    }
}
