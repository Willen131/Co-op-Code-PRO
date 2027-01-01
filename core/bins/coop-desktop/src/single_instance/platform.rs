//! OS kernel mutex / flock single-instance election and local activation IPC transport.
//! Grants foreground elevation only to the connected primary PID on Windows.

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[cfg(windows)]
mod imp {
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
            self.1 = ServerOptions::new().reject_remote_clients(true).create(&self.0)?;
            Ok(())
        }

        pub async fn accept(&mut self) -> io::Result<NamedPipeServer> {
            self.1.connect().await?;
            let next = ServerOptions::new().reject_remote_clients(true).create(&self.0)?;
            Ok(std::mem::replace(&mut self.1, next))
        }
    }

    pub async fn connect(address: &Path, wait_budget: Duration) -> io::Result<NamedPipeClient> {
        let deadline = Instant::now() + wait_budget;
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
                Err(e) if matches!(e.raw_os_error(), Some(2 | 231)) && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::{
        fs::{DirBuilder, File, TryLockError},
        os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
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

    fn socket_address(home: &Path, lock: &File) -> io::Result<PathBuf> {
        let uid = std::fs::metadata("/proc/self")
            .or_else(|_| lock.metadata())
            .map(|m| m.uid())?;
        let dir = std::env::temp_dir().join(format!("coop-code-si-{uid}"));
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let meta = std::fs::symlink_metadata(&dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "untrusted single-instance runtime directory",
            ));
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let hash = crate::boot_paths::normalize_home_hash(home);
        Ok(dir.join(format!("{}.sock", &hash[..24])))
    }

    pub fn elect(home: &Path) -> io::Result<(Option<Guard>, PathBuf)> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(home.join(".desktop.lock"))?;
        let address = socket_address(home, &lock)?;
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

    pub async fn connect(address: &Path, wait_budget: Duration) -> io::Result<UnixStream> {
        let deadline = Instant::now() + wait_budget;
        loop {
            match UnixStream::connect(address).await {
                Err(e)
                    if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                result => return result,
            }
        }
    }
}

pub use imp::*;
