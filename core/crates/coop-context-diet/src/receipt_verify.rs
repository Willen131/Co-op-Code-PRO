//! Run the configured verification with a timeout and bounded captured output.
use super::VerifyCommandOutput;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;

async fn drain_pipe<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(mut reader) = pipe {
        // Continue draining past the retained excerpt so the child cannot block.
        let _ = (&mut reader).take(1024 * 1024).read_to_end(&mut buf).await;
        let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
    }
    buf
}

fn verify_out(
    started: Instant,
    exit_code: i32,
    timed_out: bool,
    raw_output: String,
) -> VerifyCommandOutput {
    VerifyCommandOutput {
        exit_code,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        raw_output,
    }
}

pub(super) async fn run_verify_command_with_timeout(
    command: &str,
    cwd: &Path,
    timeout: Duration,
) -> VerifyCommandOutput {
    let started = Instant::now();
    #[cfg(windows)]
    let mut cmd = {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/D", "/C", command])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-lc", command]);
        c
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return verify_out(started, 1, false, format!("verify error: {err}")),
    };
    let stdout = drain_pipe(child.stdout.take());
    let stderr = drain_pipe(child.stderr.take());
    // Descendants may hold pipes open after the command itself has exited.
    let finished = async { tokio::join!(child.wait(), stdout, stderr) };
    match tokio::time::timeout(timeout, finished).await {
        Ok((Ok(status), stdout, stderr)) => {
            let mut raw = String::from_utf8_lossy(&stdout).into_owned();
            if !stderr.is_empty() {
                if !raw.is_empty() && !raw.ends_with('\n') {
                    raw.push('\n');
                }
                raw.push_str(&String::from_utf8_lossy(&stderr));
            }
            verify_out(started, status.code().unwrap_or(1), false, raw)
        }
        Ok((Err(err), _, _)) => verify_out(started, 1, false, format!("verify error: {err}")),
        Err(_) => {
            let _ = child.kill().await;
            verify_out(
                started,
                124,
                true,
                format!("verify command timed out after {}ms", timeout.as_millis()),
            )
        }
    }
}
