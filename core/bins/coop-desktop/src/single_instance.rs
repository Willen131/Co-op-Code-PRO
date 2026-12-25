//! @layer L4
//! @purpose Elect a resident host per home and forward secondary CLI activations to its UI pump.
//! @invariants Elect before backend startup, cap frames and deadlines, acknowledge only after restore.
//! @public-surface launch, wake_default, Primary

use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant},
};

use std::sync::Arc;
use crate::shutdown::ShutdownCoordinator;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    runtime::Runtime,
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::{
    native_host::{NativePlatformWebViewHooks, PUMP_WAKE},
    tray_window::{ActivationTrigger, RESTORE_TARGET_BUDGET_MS, TrayWindowController},
};

#[cfg(test)]
const BUDGET: Duration = Duration::from_millis(RESTORE_TARGET_BUDGET_MS);
const PIPE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME: u64 = 256 * 1024;

#[derive(Serialize, Deserialize)]
struct Activation {
    command: String,
    args: Vec<String>,
    cwd: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    status: String,
    elapsed_ms: u64,
}

struct Request {
    payload: String,
    response: oneshot::Sender<Reply>,
}

pub struct Primary {
    pending: mpsc::Receiver<Request>,
    shutdown: Arc<ShutdownCoordinator>,
}

impl Drop for Primary {
    fn drop(&mut self) {
        self.begin_shutdown();
    }
}

impl Primary {
    pub fn begin_shutdown(&mut self) {
        self.shutdown.request_stop();
        self.pending.close();
        while let Ok(request) = self.pending.try_recv() {
            let _ = request.response.send(Reply { status: "shutting_down".into(), elapsed_ms: 0 });
        }
    }

    pub(crate) fn activate_pending(
        &mut self,
        tray: &mut TrayWindowController<NativePlatformWebViewHooks>,
    ) {
        while let Ok(request) = self.pending.try_recv() {
            if self.shutdown.is_stopping() || request.response.is_closed() {
                continue;
            }
            let restore_started = Instant::now();
            let result = tray.restore_from_tray(ActivationTrigger::ActivationPipe(request.payload));
            let status = match result {
                Ok(_) => {
                    tray.hooks().activate();
                    "ok"
                }
                Err(error) => {
                    tracing::error!(%error, "activation failed");
                    "error"
                }
            };
            let elapsed_ms = restore_started.elapsed().as_millis() as u64;
            tracing::info!(status, elapsed_ms, within_200ms = elapsed_ms < RESTORE_TARGET_BUDGET_MS, "desktop activation");
            let _ = request.response.send(Reply {
                status: status.to_owned(),
                elapsed_ms,
            });
        }
    }
}

async fn read_frame(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_FRAME))
        .read_line(&mut line)
        .await?;
    if !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete activation frame",
        ));
    }
    line.pop();
    Ok(line)
}

async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    data: &impl Serialize,
) -> io::Result<()> {
    let mut frame = serde_json::to_vec(data)?;
    frame.push(b'\n');
    if frame.len() as u64 > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "activation too large",
        ));
    }
    stream.write_all(&frame).await
}

async fn serve(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    tx: mpsc::Sender<Request>,
    shutting_down: Arc<ShutdownCoordinator>,
) -> io::Result<()> {
    let payload = read_frame(&mut stream).await?;
    let activation: Activation = serde_json::from_str(&payload)?;
    if activation.command != "activate" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unknown command",
        ));
    }
    if shutting_down.is_stopping() {
        write_frame(
            &mut stream,
            &Reply { status: String::from("shutting_down"), elapsed_ms: 0 },
        )
        .await?;
        let _ = stream.flush().await;
        return Ok(());
    }
    let (response, reply) = oneshot::channel();
    tx.try_send(Request {
        payload,
        response,
    })
    .map_err(io::Error::other)?;
    PUMP_WAKE.notify_one();
    crate::native_host::signal_ui_wake();
    write_frame(&mut stream, &reply.await.map_err(io::Error::other)?).await?;
    stream.flush().await
}

async fn listen(
    mut listener: platform::Listener,
    tx: mpsc::Sender<Request>,
    shutdown: Arc<ShutdownCoordinator>,
) -> io::Result<()> {
    let mut connections = tokio::task::JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = shutdown.stopped() => break Ok(()),
            completed = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(err)) = completed {
                    tracing::warn!(%err, "activation task failed");
                }
            }
            accepted = listener.accept(), if connections.len() < 16 => {
                let stream = match accepted {
                    Ok(stream) => stream,
                    Err(err) => {
                        tracing::warn!(%err, "activation accept failed");
                        if let Err(err) = listener.recover() {
                            break Err(err);
                        }
                        continue;
                    }
                };
                let tx = tx.clone();
                let sd = shutdown.clone();
                connections.spawn(async move {
                    let _ = timeout(PIPE_TIMEOUT, serve(stream, tx, sd)).await;
                });
            }
        }
    };
    drop(listener);
    if timeout(Duration::from_millis(100), async {
        while connections.join_next().await.is_some() {}
    }).await.is_err() {
        connections.shutdown().await;
    }
    result
}

async fn forward(address: &Path, args: &[&str]) -> io::Result<Reply> {
    let mut stream = platform::connect(address).await?;
    let request = Activation {
        command: "activate".to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: std::env::current_dir()?,
    };
    write_frame(&mut stream, &request).await?;
    let reply: Reply = serde_json::from_str(&read_frame(&mut stream).await?)?;
    if reply.status != "ok" {
        return Err(io::Error::other("primary failed to restore window"));
    }
    Ok(reply)
}

pub fn wake_default(home: &Path) -> Option<ExitCode> {
    let home = home.canonicalize().ok()?;
    #[cfg(unix)]
    if !home.join(".desktop.sock").exists() {
        return None;
    }
    let (guard, address) = platform::elect(&home).ok()?;
    if guard.is_some() {
        return None;
    }
    Some(send(&address, &[], Instant::now()).unwrap_or(ExitCode::FAILURE))
}

fn send(address: &Path, args: &[&str], start: Instant) -> io::Result<ExitCode> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let reply = runtime.block_on(async {
        timeout(
            PIPE_TIMEOUT.saturating_sub(start.elapsed()),
            forward(address, args),
        )
        .await?
    })?;
    println!("{}", serde_json::to_string(&reply)?);
    Ok(ExitCode::SUCCESS)
}

pub fn launch(
    home: &Path,
    args: &[&str],
    run: impl FnOnce(Primary, &Runtime) -> ExitCode,
) -> io::Result<ExitCode> {
    let start = Instant::now();
    std::fs::create_dir_all(home)?;
    let home = home.canonicalize()?;
    let (guard, address) = platform::elect(&home)?;
    let Some(guard) = guard else {
        return send(&address, args, start);
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (tx, pending) = mpsc::channel(16);
    let listener = {
        let _entered = runtime.enter();
        platform::Listener::bind(address)?
    };
    let shutdown = Arc::new(ShutdownCoordinator::default());
    let listener = runtime.spawn(listen(listener, tx, shutdown.clone()));
    let exit = run(Primary { pending, shutdown: shutdown.clone() }, &runtime);
    shutdown.request_stop();
    let result = runtime.block_on(listener);
    runtime.shutdown_timeout(Duration::from_secs(2));
    drop(guard);
    result.map_err(io::Error::other)??;
    Ok(exit)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };

    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const WAIT_ABANDONED: u32 = 0x0000_0080;

    pub struct Guard(OwnedHandle, std::marker::PhantomData<*mut ()>);

    impl Drop for Guard {
        fn drop(&mut self) {
            // SAFETY: only the creating thread can drop this non-Send owner.
            unsafe {
                ReleaseMutex(self.0.as_raw_handle());
            }
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(
            attributes: *mut std::ffi::c_void,
            owner: i32,
            name: *const u16,
        ) -> RawHandle;
        fn WaitForSingleObject(handle: RawHandle, millis: u32) -> u32;
        fn GetNamedPipeServerProcessId(pipe: RawHandle, pid: *mut u32) -> i32;
        fn ReleaseMutex(mutex: RawHandle) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn AllowSetForegroundWindow(pid: u32) -> i32;
    }

    pub fn elect(home: &Path) -> io::Result<(Option<Guard>, PathBuf)> {
        let hash = crate::boot_paths::normalize_home_hash(home);
        let name: Vec<_> = format!("Local\\CoopCodeDesktop.SingleInstance.{hash}\0")
            .encode_utf16()
            .collect();
        let address = PathBuf::from(format!("\\\\.\\pipe\\coop-desktop-instance-{hash}"));
        // SAFETY: no borrowed security descriptor, and name is NUL terminated.
        let raw = unsafe { CreateMutexW(std::ptr::null_mut(), 1, name.as_ptr()) };
        let error = io::Error::last_os_error();
        if raw.is_null() {
            return Err(error);
        }
        // SAFETY: this is a new, owned kernel handle. Object existence elects the primary.
        let guard = unsafe { OwnedHandle::from_raw_handle(raw) };
        let won = if error.raw_os_error() != Some(183) {
            true
        } else {
            // SAFETY: non-blocking probe to reclaim abandoned mutex from a crashed primary.
            let wait = unsafe { WaitForSingleObject(guard.as_raw_handle(), 0) };
            wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED
        };
        Ok((won.then(|| Guard(guard, std::marker::PhantomData)), address))
    }

    pub struct Listener(PathBuf, NamedPipeServer);

    impl Listener {
        pub fn bind(address: PathBuf) -> io::Result<Self> {
            let mut last_err = None;
            for attempt in 0..10 {
                match ServerOptions::new()
                    .first_pipe_instance(true)
                    .reject_remote_clients(true)
                    .create(&address)
                {
                    Ok(server) => return Ok(Self(address, server)),
                    Err(err) if matches!(err.raw_os_error(), Some(5 | 231)) && attempt < 9 => {
                        last_err = Some(err);
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(last_err.unwrap_or_else(|| io::Error::other("pipe bind retry exhausted")))
        }

        pub fn recover(&mut self) -> io::Result<()> {
            self.1 = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.0)?;
            Ok(())
        }

        pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
            self.1.connect().await?;
            let next = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.0)?;
            Ok(std::mem::replace(&mut self.1, next))
        }
    }

    pub async fn connect(address: &Path) -> io::Result<NamedPipeClient> {
        loop {
            match ClientOptions::new().open(address) {
                Ok(pipe) => {
                    let mut pid = 0;
                    // SAFETY: grant only the connected primary permission to raise its window.
                    unsafe {
                        if GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) != 0 {
                            AllowSetForegroundWindow(pid);
                        }
                    }
                    return Ok(pipe);
                }
                Err(e) if matches!(e.raw_os_error(), Some(2 | 231)) => {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::{
        fs::{File, TryLockError},
        os::unix::fs::PermissionsExt,
    };
    use tokio::net::{UnixListener, UnixStream};

    pub struct Guard {
        _lock: File,
        address: PathBuf,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.address);
        }
    }

    pub fn elect(home: &Path) -> io::Result<(Option<Guard>, PathBuf)> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(home.join(".desktop.lock"))?;
        let address = home.join(".desktop.sock");
        let guard = match lock.try_lock() {
            Ok(()) => Some(Guard {
                _lock: lock,
                address: address.clone(),
            }),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(e)) => return Err(e),
        };
        Ok((guard, address))
    }

    pub struct Listener(UnixListener);
    impl Listener {
        pub fn bind(address: PathBuf) -> io::Result<Self> {
            if address.symlink_metadata().is_ok() {
                std::fs::remove_file(&address)?;
            }
            let socket = UnixListener::bind(&address)?;
            std::fs::set_permissions(address, std::fs::Permissions::from_mode(0o600))?;
            Ok(Self(socket))
        }
        pub fn recover(&mut self) -> io::Result<()> {
            Ok(())
        }
        pub async fn accept(&mut self) -> io::Result<UnixStream> {
            self.0.accept().await.map(|pair| pair.0)
        }
    }
    pub async fn connect(address: &Path) -> io::Result<UnixStream> {
        loop {
            match UnixStream::connect(address).await {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                result => return result,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tray_window::{HostPlatform, InRamAssetStore, WebViewControllerState};

    #[test]
    fn secondary_exits_zero_after_restoring_and_recording_arguments()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = std::env::temp_dir().join(format!("coop-instance-{}", std::process::id()));
        let hooks = NativePlatformWebViewHooks::create_initial(false, None, None)?;
        let mut tray = TrayWindowController::new(
            HostPlatform::current(),
            1,
            1,
            InRamAssetStore::with_minimal_shell(),
            hooks,
        );
        tray.suspend_to_tray("#/".to_owned(), Vec::new())?;
        let args = ["--open", "coop-code://thread/42", "relative folder"];
        let code = launch(&home, &[], |mut primary, runtime| {
            let other_home = home.join(".");
            let secondary = std::thread::spawn(move || {
                let start = Instant::now();
                let outcome = launch(&other_home, &args, |_, _| ExitCode::FAILURE);
                (outcome, start.elapsed())
            });
            let woke = runtime.block_on(async {
                timeout(BUDGET, async {
                    while primary.pending.is_empty() {
                        PUMP_WAKE.notified().await;
                    }
                })
                .await
            });
            assert!(woke.is_ok());
            primary.activate_pending(&mut tray);
            let Ok((Ok(exit), elapsed)) = secondary.join() else {
                return ExitCode::FAILURE;
            };
            assert!(elapsed < BUDGET, "secondary elapsed {elapsed:?}");
            assert_eq!(exit, ExitCode::SUCCESS);
            exit
        })?;
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(matches!(
            tray.controller_state(),
            WebViewControllerState::Active { .. }
        ));
        let recorded = tray.mark_renderer_ready();
        assert_eq!(recorded.len(), 1);
        let payload: Activation = serde_json::from_str(&recorded[0])?;
        assert_eq!(payload.args, args);
        assert_eq!(payload.cwd, std::env::current_dir()?);
        #[cfg(unix)]
        std::fs::remove_file(home.join(".desktop.lock"))?;
        std::fs::remove_dir(home)?;
        Ok(())
    }

    #[test]
    fn custom_home_dirs_elect_independently_without_collision() -> Result<(), Box<dyn std::error::Error>> {
        let home_a = std::env::temp_dir().join(format!("coop-iso-a-{}", std::process::id()));
        let home_b = std::env::temp_dir().join(format!("coop-iso-b-{}", std::process::id()));
        std::fs::create_dir_all(&home_a)?;
        std::fs::create_dir_all(&home_b)?;
        let (guard_a, addr_a) = platform::elect(&home_a.canonicalize()?)?;
        let (guard_b, addr_b) = platform::elect(&home_b.canonicalize()?)?;
        assert!(guard_a.is_some());
        assert!(guard_b.is_some());
        assert_ne!(addr_a, addr_b);
        drop(guard_a);
        drop(guard_b);
        let _ = std::fs::remove_dir_all(&home_a);
        let _ = std::fs::remove_dir_all(&home_b);
        Ok(())
    }
}
