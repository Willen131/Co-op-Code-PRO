//! Run guarded Git commands against selected checkpoints.
use super::{Context, GatewayError, RpcResult, patch, unavailable, workspace};
use coop_process_guard::{GuardedChild, SpawnSpec};
use std::{ffi::OsString, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Semaphore,
};

static LIMIT: Semaphore = Semaphore::const_new(8);
pub(super) const MAX_BYTES: usize = 10_000_000;

fn failed() -> GatewayError {
    unavailable("Git checkpoint comparison failed or a checkpoint ref is unavailable")
}

pub(super) fn compare(ctx: Context, ignore: bool) -> RpcResult<String> {
    let _permit = LIMIT.try_acquire().map_err(|_| GatewayError::RateLimited {
        reason: "Too many concurrent checkpoint comparisons".into(),
    })?;
    let repo = workspace::repository(&ctx)?;
    // The synchronous gateway entry can also be called from inside a Tokio runtime.
    let run = move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| failed())?;
        runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(30),
                patch::render(&Git(&repo), &ctx.from, &ctx.to, ignore),
            )
            .await
            .map_err(|_| unavailable("Git checkpoint comparison timed out"))?
        })
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::Builder::new()
            .spawn(run)
            .map_err(|_| failed())?
            .join()
            .map_err(|_| failed())?
    } else {
        run()
    }
}

pub(super) struct Git<'a>(&'a Path);

impl Git<'_> {
    pub(super) async fn read(&self, args: &[&str], input: &str) -> RpcResult<String> {
        let bytes = self.output(args, input, MAX_BYTES).await?;
        if bytes.len() > MAX_BYTES {
            return Err(GatewayError::PayloadTooLarge {
                max_bytes: MAX_BYTES,
            });
        }
        String::from_utf8(bytes).map_err(|_| unavailable("Invalid UTF-8 in checkpoint metadata"))
    }

    pub(super) async fn output(
        &self,
        args: &[&str],
        input: &str,
        limit: usize,
    ) -> RpcResult<Vec<u8>> {
        let mut argv = vec![OsString::from("-C"), self.0.as_os_str().to_owned()];
        argv.extend(
            [
                "--git-dir=.git",
                "--work-tree=.",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "safe.bareRepository=explicit",
                "-c",
                "core.longpaths=true",
                "-c",
                "log.showSignature=false",
                "-c",
                "diff.relative=false",
                "-c",
                "diff.suppressBlankEmpty=false",
                "-c",
                "protocol.allow=never",
            ]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from),
        );
        let mut envs: Vec<_> = [
            "PATH",
            "SystemRoot",
            "WINDIR",
            "TEMP",
            "TMP",
            "TMPDIR",
            "SystemDrive",
        ]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|v| (OsString::from(key), v)))
        .collect();
        envs.extend(
            [
                ("GIT_CONFIG_NOSYSTEM", "1"),
                (
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                ),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
                ("GIT_ALLOW_PROTOCOL", ""),
            ]
            .map(|(k, v)| (k.into(), v.into())),
        );
        let mut child = GuardedChild::spawn(SpawnSpec {
            program: "git".into(),
            cwd: None,
            args: argv,
            env_clear: true,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .map_err(|_| failed())?;
        let mut stdin = child.take_stdin().ok_or_else(failed)?;
        let mut stdout = child
            .take_stdout()
            .ok_or_else(failed)?
            .take(limit as u64 + 1);
        let mut stderr = child.take_stderr().ok_or_else(failed)?;
        let mut bytes = Vec::new();
        let write = async move {
            stdin.write_all(input.as_bytes()).await?;
            stdin.shutdown().await
        };
        let drain = async {
            let mut sink = tokio::io::sink();
            tokio::io::copy(&mut stderr, &mut sink).await
        };
        let read = async {
            stdout.read_to_end(&mut bytes).await?;
            if bytes.len() > limit {
                child.kill_tree().map_err(std::io::Error::other)?;
            }
            Ok::<_, std::io::Error>(())
        };
        tokio::try_join!(write, drain, read).map_err(|_| failed())?;
        let status = child.wait().await.map_err(|_| failed())?;
        if !status.success() && bytes.len() <= limit {
            return Err(failed());
        }
        Ok(bytes)
    }
}
