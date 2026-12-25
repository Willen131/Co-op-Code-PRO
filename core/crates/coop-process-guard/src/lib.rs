//! @layer L1
//! @purpose Bind child process trees to their guard and isolate auxiliary pipes.
//! @invariants Only the intended child receives auxiliary write ends.
//! @public-surface BrowserPipe, browser::executable, SpawnSpec, GuardedChild, AnonymousPipePair, create_noninheritable_pipe_pair, ProcessGuardError, WIN32_CREATE_NO_WINDOW, apply_no_window, apply_no_window_tokio, silent_command, silent_tokio_command
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use tokio::process::{ChildStderr, ChildStdin, ChildStdout};

mod pipes;
pub mod browser;
mod browser_pipe;
pub use browser_pipe::BrowserPipe;
#[cfg(windows)]
mod private_file;
#[cfg(windows)]
mod win_cmdline;
#[cfg(windows)]
mod win_spawn;
#[cfg(windows)]
pub use private_file::create_private_file;
#[cfg(unix)]
pub fn create_private_file(path: &std::path::Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().mode(0o600).write(true).create_new(true).open(path)
}
#[cfg(unix)]
#[path = "unix_guard.rs"]
mod platform;
#[cfg(windows)]
#[path = "win_job.rs"]
mod platform;

pub use pipes::{AnonymousPipePair, create_noninheritable_pipe_pair};

/// Windows `CREATE_NO_WINDOW` creation flag to suppress console windows for headless children.
pub const WIN32_CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Applies `WIN32_CREATE_NO_WINDOW` on Windows (no-op elsewhere).
/// Callers adding other creation flags must OR them with `WIN32_CREATE_NO_WINDOW`.
pub fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(WIN32_CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Applies `WIN32_CREATE_NO_WINDOW` to a Tokio command on Windows (no-op elsewhere).
/// Callers adding other creation flags must OR them with `WIN32_CREATE_NO_WINDOW`.
pub fn apply_no_window_tokio(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    cmd.creation_flags(WIN32_CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Creates a standard command configured with `WIN32_CREATE_NO_WINDOW` on Windows.
pub fn silent_command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    apply_no_window(&mut cmd);
    cmd
}

/// Creates a Tokio command configured with `WIN32_CREATE_NO_WINDOW` on Windows.
pub fn silent_tokio_command(program: impl AsRef<OsStr>) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    apply_no_window_tokio(&mut cmd);
    cmd
}

#[derive(Debug, thiserror::Error)]
pub enum ProcessGuardError {
    #[error("guard attach failed: {reason}")]
    AttachFailed { reason: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Debug)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub env_clear: bool,
    pub envs: Vec<(OsString, OsString)>,
    pub kill_on_parent_death: bool,
    pub hide_window: bool,
    /// Each COOP_PIPE_<index> gives the child a child-to-parent writable fd or handle in decimal.
    /// For parent-to-child stdin-piped bootstrap, use `GuardedChild::take_stdin`.
    pub extra_pipes: usize,
}

#[derive(Debug)]
pub struct GuardedChild {
    pid: u32,
    process: platform::Process,
    pipes: Vec<Option<File>>,
}

impl GuardedChild {
    pub fn spawn(spec: SpawnSpec) -> Result<Self, ProcessGuardError> {
        let mut command = Command::new(spec.program);
        command.args(spec.args);
        if let Some(cwd) = spec.cwd {
            command.current_dir(cwd);
        }
        if spec.env_clear {
            command.env_clear();
        }
        command
            .envs(spec.envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut pipes = Vec::new();
        let mut writers = Vec::new();
        for index in 0..spec.extra_pipes {
            let (reader, writer) = pipes::open()?;
            command.env(
                format!("COOP_PIPE_{index}"),
                pipes::raw(&writer).to_string(),
            );
            pipes.push(Some(reader));
            writers.push(writer);
        }
        let (pid, process) = platform::spawn(
            command,
            writers,
            spec.kill_on_parent_death,
            spec.hide_window,
            spec.env_clear,
            true,
        )?;
        Ok(Self {
            pid,
            process,
            pipes,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.process.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.process.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.process.stderr.take()
    }

    pub fn take_extra_pipe(&mut self, index: usize) -> Option<File> {
        self.pipes.get_mut(index)?.take()
    }

    pub fn kill_tree(&mut self) -> Result<(), ProcessGuardError> {
        Ok(self.process.kill_tree()?)
    }

    /// Terminates the full guarded process tree and blocks until all descendant processes exit.
    pub fn kill_tree_and_wait(&mut self, timeout: Duration) -> Result<(), ProcessGuardError> {
        self.process.stdin.take();
        Ok(self.process.kill_tree_and_wait(timeout)?)
    }

    pub async fn wait(&mut self) -> Result<ExitStatus, ProcessGuardError> {
        self.process.stdin.take();
        Ok(self.process.wait().await?)
    }
}

impl Drop for GuardedChild {
    fn drop(&mut self) {
        let _ = self.kill_tree();
    }
}

#[cfg(test)]
mod tests;
