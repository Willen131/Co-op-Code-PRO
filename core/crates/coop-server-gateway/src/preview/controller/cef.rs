use super::*;
use coop_preview_protocol::{CefControl, CefIo, installed_binary};
use coop_process_guard::{GuardedChild, SpawnSpec};
use std::env;
use tokio::runtime::Handle;

pub(super) struct Sidecar {
    child: GuardedChild,
    control: CefControl,
    _io: CefIo,
    events: broadcast::Receiver<Arc<Value>>,
}

impl Sidecar {
    pub(super) fn launch(profile: &Path, extensions: &Path) -> Result<Self, &'static str> {
        let program = installed_binary(extensions)
            .ok_or("Install Edge, Chrome, Chromium or the CEF browser extension for preview")?;
        let mut envs = vec![];
        for key in [
            "SystemRoot",
            "WINDIR",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "LANG",
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "DISPLAY",
            "XAUTHORITY",
            "XDG_RUNTIME_DIR",
        ] {
            if let Some(value) = env::var_os(key) {
                envs.push((key.into(), value));
            }
        }
        for key in ["TEMP", "TMP", "TMPDIR"] {
            envs.push((key.into(), profile.as_os_str().to_owned()));
        }
        // Without --host-pid the sidecar never duplicates OSR handles into the server.
        let mut child = GuardedChild::spawn(SpawnSpec {
            cwd: program.parent().map(Path::to_path_buf),
            program,
            args: vec![
                "--remote-debugging-pipe".into(),
                "--software-fallback".into(),
            ],
            env_clear: true,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .map_err(|_| "Cannot start CEF preview")?;
        let input = child.take_stdin().ok_or("Missing CEF input")?;
        let output = child.take_stdout().ok_or("Missing CEF output")?;
        if let Some(mut err) = child.take_stderr() {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
            });
        }
        let (control, io) = CefControl::attach(input, output, None);
        let events = control
            .events(None)
            .map_err(|_| "Cannot subscribe to CEF")?;
        let mut sidecar = Self {
            child,
            control,
            _io: io,
            events,
        };
        sidecar
            .call("Target.createTarget", json!({"url":"about:blank"}))
            .map_err(|_| "Cannot create CEF page")?;
        sidecar
            .call(
                "Coop.resize",
                json!({"width":1280,"height":800,"scaleFactor":1}),
            )
            .map_err(|_| "Cannot size CEF page")?;
        Ok(sidecar)
    }
    pub(super) fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        Handle::current()
            .block_on(
                self.control
                    .call(None, method, params, Duration::from_secs(15)),
            )
            .map_err(|e| e.to_string())
    }
    pub(super) fn drain(&mut self, stop: &CancellationToken) -> Vec<Value> {
        let mut events = vec![];
        for _ in 0..64 {
            match self.events.try_recv() {
                Ok(event) => events.push(Arc::unwrap_or_clone(event)),
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Closed) => {
                    stop.cancel();
                    break;
                }
            }
        }
        events
    }
}
impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill_tree_and_wait(Duration::from_secs(2));
    }
}
