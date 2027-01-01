//! Direct Win32 pseudoconsole transport. The pool only uses portable-pty's
//! child traits to share the exit waiter with other backends.
use std::collections::BTreeMap;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::Arc;

use portable_pty::{Child, ChildKiller, ExitStatus, PtySize};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};

use super::{PtySessionConfig, ShellCandidate, Spawned};
use crate::shell_resolver::{env_get_ci, uses_msys_runtime, windows_executable};

#[path = "conpty_process.rs"]
mod process;

pub(super) struct Console(HPCON);

fn check_hr(operation: &str, result: i32) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::other(format!(
            "{operation}: HRESULT {result:#010x}"
        )));
    }
    Ok(())
}

impl Console {
    fn open(config: &PtySessionConfig) -> io::Result<(Self, io::PipeReader, io::PipeWriter)> {
        let (input, writer) = io::pipe()?;
        let (reader, output) = io::pipe()?;
        let size = COORD {
            X: config.cols as i16,
            Y: config.rows as i16,
        };
        let mut console = 0;
        // SAFETY: dimensions are checked by the pool. The synchronous pipe ends
        // remain valid until ConPTY has duplicated them. No cursor handshake.
        let result = unsafe {
            CreatePseudoConsole(
                size,
                input.as_raw_handle(),
                output.as_raw_handle(),
                0,
                &mut console,
            )
        };
        check_hr("CreatePseudoConsole", result)?;
        // Keeping the host's copy of output alive would prevent EOF on reader.
        drop((input, output));
        Ok((Self(console), reader, writer))
    }

    pub(super) fn resize(&self, size: PtySize) -> io::Result<()> {
        let coord = COORD {
            X: size.cols as i16,
            Y: size.rows as i16,
        };
        // SAFETY: the session master mutex serializes resize with close.
        check_hr("ResizePseudoConsole", unsafe {
            ResizePseudoConsole(self.0, coord)
        })
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: sole owner. The exit waiter closes from outside the reader
        // so synchronous ClosePseudoConsole can flush pending output.
        unsafe { ClosePseudoConsole(self.0) };
    }
}

#[derive(Clone, Debug)]
struct Job(Arc<OwnedHandle>);

impl Job {
    fn new(msys: bool) -> io::Result<Self> {
        // SAFETY: null arguments create an unnamed non-inheritable job.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateJobObjectW returned a unique handle.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // MSYS fork helpers request breakaway routinely. Keep their whole tree
        // contained, while ordinary shells can still launch detached GUI apps.
        if !msys {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        }
        // SAFETY: limits has the layout and size required by this information class.
        if unsafe {
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(Arc::new(job)))
    }
}

impl ChildKiller for Job {
    fn kill(&mut self) -> io::Result<()> {
        // SAFETY: this job was bound atomically at spawn, never reopened by PID.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

#[derive(Debug)]
struct ShellProcess {
    process: OwnedHandle,
    pid: u32,
    job: Job,
}

impl ChildKiller for ShellProcess {
    fn kill(&mut self) -> io::Result<()> {
        self.job.kill()
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        self.job.clone_killer()
    }
}

impl ShellProcess {
    fn status(&self, timeout: u32) -> io::Result<Option<ExitStatus>> {
        let handle = self.process.as_raw_handle();
        // SAFETY: self owns the process for both calls. Check the signal first
        // because STILL_ACTIVE (259) is also a valid application exit code.
        match unsafe { WaitForSingleObject(handle, timeout) } {
            WAIT_TIMEOUT => return Ok(None),
            WAIT_OBJECT_0 => {}
            _ => return Err(io::Error::last_os_error()),
        }
        let mut code = 0;
        // SAFETY: code is writable and handle belongs to a signalled process.
        if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(ExitStatus::with_exit_code(code)))
    }
}

impl Child for ShellProcess {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.status(0)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.status(INFINITE)?
            .ok_or_else(|| io::Error::other("process wait timed out"))
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn as_raw_handle(&self) -> Option<RawHandle> {
        Some(self.process.as_raw_handle())
    }
}

pub(super) fn spawn_candidate(
    candidate: &ShellCandidate,
    config: &PtySessionConfig,
    env: &BTreeMap<String, String>,
) -> io::Result<Spawned> {
    let cwd = match &config.cwd {
        Some(dir) => std::path::absolute(dir)?,
        None => env_get_ci(env, "USERPROFILE")
            .map(std::path::PathBuf::from)
            .filter(|dir| dir.is_dir())
            .map_or_else(std::env::current_dir, Ok)?,
    };
    let exe = windows_executable(&candidate.shell, &cwd, env)?;
    let mut command = process::Command::new(&exe, &candidate.args, &cwd, env)?;
    let job = Job::new(uses_msys_runtime(&exe))?;
    let (master, reader, writer) = Console::open(config)?;
    let child = command.spawn(&master, job)?;
    Ok(Spawned {
        master,
        child: Box::new(child),
        reader: Box::new(reader),
        writer: Box::new(writer),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::JobObjects::{
        JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, QueryInformationJobObject,
    };

    #[test]
    fn msys_jobs_forbid_both_breakaway_modes() -> io::Result<()> {
        for msys in [false, true] {
            let job = Job::new(msys)?;
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // SAFETY: the buffer matches the information class and the job remains open.
            if unsafe {
                QueryInformationJobObject(
                    job.0.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw mut limits).cast(),
                    size_of_val(&limits) as u32,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let flags = limits.BasicLimitInformation.LimitFlags;
            assert_ne!(flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, 0);
            assert_eq!(flags & JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, 0);
            assert_eq!(flags & JOB_OBJECT_LIMIT_BREAKAWAY_OK == 0, msys);
        }
        Ok(())
    }

    #[test]
    fn pathext_skips_invalid_entries_and_never_replaces_a_suffix() -> io::Result<()> {
        let system = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("missing SystemRoot"))?,
        )
        .join("System32");
        let env = BTreeMap::from([
            ("Path".into(), format!(";\"{}\"", system.display())),
            ("Pathext".into(), ";invalid;.;.bad/path;.eXe".into()),
        ]);
        let cwd = std::env::temp_dir();
        let cmd = windows_executable("cmd", &cwd, &env)?;
        assert!(
            cmd.to_string_lossy()
                .eq_ignore_ascii_case(&system.join("cmd.exe").to_string_lossy())
        );
        assert!(windows_executable("cmd.other", &cwd, &env).is_err());
        assert!(windows_executable("cmd.com", &cwd, &env).is_err());
        assert!(!uses_msys_runtime(&cmd));
        if let Some(root) = std::env::var_os("ProgramFiles") {
            let bash = std::path::PathBuf::from(root).join(r"Git\bin\bash.exe");
            if bash.is_file() {
                assert!(uses_msys_runtime(&bash));
            }
        }
        Ok(())
    }
}
