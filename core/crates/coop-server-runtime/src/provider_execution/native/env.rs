//! Instance-local environment, bounded stderr tail capture, and native CLI argument/option helpers.
use super::*;
use tokio::io::AsyncReadExt;

const STDERR_TAIL_BYTES: usize = 8 * 1024;

pub(crate) fn sanitized_process_env(
    overrides: &[(String, String)],
    extra: &[(String, String)],
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    coop_provider_core::process_env::provider_environment(
        overrides
            .iter()
            .chain(extra)
            .map(|(k, v)| (k.into(), v.into())),
    )
}

pub(crate) fn spawn_stderr_tail(
    stderr: tokio::process::ChildStderr,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(read_stderr_tail(stderr))
}

async fn read_stderr_tail(mut stderr: impl tokio::io::AsyncRead + Unpin) -> String {
    let mut tail = std::collections::VecDeque::with_capacity(STDERR_TAIL_BYTES);
    let mut buf = [0u8; 2048];
    loop {
        let n = match stderr.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                tracing::debug!(kind = ?err.kind(), "Provider stderr read failed");
                break;
            }
        };
        let discard = (tail.len() + n).saturating_sub(STDERR_TAIL_BYTES);
        if discard > 0 {
            tail.drain(..discard);
            while matches!(tail.front(), Some(0x80..=0xbf)) {
                tail.pop_front();
            }
        }
        tail.extend(&buf[..n]);
    }
    let text = String::from_utf8_lossy(tail.make_contiguous());
    text[text.ceil_char_boundary(text.len().saturating_sub(STDERR_TAIL_BYTES))..]
        .trim()
        .to_owned()
}

pub(in crate::provider_execution) fn supports_options(driver: &str, options: &Value) -> bool {
    crate::provider_execution::validate_driver_options(driver, options).is_ok()
}

pub(super) fn option_by_id<'a>(job: &'a Job, id: &str) -> Option<&'a str> {
    option_pairs(job).find_map(|(key, value)| (key == id).then_some(value))
}

pub(super) fn option_pairs(job: &Job) -> impl Iterator<Item = (&str, &str)> {
    job.effective_selection()["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|opt| Some((opt["id"].as_str()?, opt["value"].as_str()?)))
}

pub(super) fn full(job: &Job) -> bool {
    !job.access.read_only && job.access.mode == RuntimeMode::FullAccess
}

pub(super) fn arguments(program: &Program, job: &Job) -> Result<Vec<String>> {
    let args = match program.driver {
        "antigravity" => acp::ANTIGRAVITY_ACP_ARGS,
        "grok" => acp::grok_acp_spawn_args(Some(if job.access.read_only {
            RuntimeMode::ApprovalRequired
        } else {
            job.access.mode
        })),
        "kiro" => acp::KIRO_ACP_ARGS,
        "fx" => acp::FX_ACP_ARGS,
        "acpRegistry" => return Ok(program.args.clone()),
        "muse" => {
            return Ok(coop_provider_muse::launch::serve_args(
                job.access.mode,
                job.access.read_only,
                true,
            ));
        }
        "pi" => return pi::arguments(program, job),
        "cursor" => return cursor::arguments(job),
        _ => return Err("unknown provider protocol".into()),
    };
    Ok(args.iter().map(|s| s.to_string()).collect())
}

pub(super) fn model(job: &Job) -> Result<&str> {
    job.effective_selection()["model"]
        .as_str()
        .filter(|m| !m.starts_with('-') && !m.contains(char::is_control))
        .ok_or_else(|| "invalid model".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_instance_keys_reach_the_child() {
        let clean = sanitized_process_env(&[], &[]);
        assert!(
            !clean
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("ANTHROPIC_API_KEY"))
        );
        let env = sanitized_process_env(&[("ANTHROPIC_API_KEY".into(), "one".into())], &[]);
        assert_eq!(
            env.iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("ANTHROPIC_API_KEY"))
                .map(|(_, v)| v.to_string_lossy())
                .collect::<Vec<_>>(),
            ["one"]
        );
    }

    #[tokio::test]
    async fn guarded_provider_inherits_only_allowed_and_instance_variables()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        const MODE: &str = "PROVIDER_ENV_TEST_STAGE";
        const DENIED: &[&str] = &[
            "CARGO_REGISTRY_TOKEN",
            "CARGO_REGISTRIES_PRIVATE_TOKEN",
            "CARGO_TARGET_DIR",
            "SCCACHE_KEY",
            "SCCACHE_SECRET",
            "SCCACHE_PASSWORD",
            "RUSTC_WORKSPACE_WRAPPER",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "GH_TOKEN",
            "COOP_CODE_PRIVATE",
            "META_API_KEY",
            "NODE_OPTIONS",
            "OPENCODE_PASSWORD",
            "OPENCODE_SERVER_PASSWORD",
            "OPENCODE_CONFIG_CONTENT",
        ];
        const TOOLCHAIN: &[(&str, &str)] = &[
            ("XDG_CONFIG_HOME", "instance-config"),
            ("XDG_DATA_HOME", "instance-data"),
            ("XDG_STATE_HOME", "instance-state"),
            ("XDG_CACHE_HOME", "instance-cache"),
            ("CARGO_HOME", "cargo"),
            ("RUSTUP_HOME", "rustup"),
            ("CARGO_BUILD_JOBS", "4"),
            ("SCCACHE_DIR", "compiler-cache"),
            ("SCCACHE_CACHE_SIZE", "10G"),
            ("RUSTC_WRAPPER", "sCCache.EXE"),
        ];
        let test = "provider_execution::native::env::tests::guarded_provider_inherits_only_allowed_and_instance_variables";
        let spawn = |envs| {
            GuardedChild::spawn(SpawnSpec {
                program: std::env::current_exe()?,
                args: ["--exact", test, "--nocapture"].map(Into::into).to_vec(),
                cwd: None,
                env_clear: true,
                envs,
                kill_on_parent_death: true,
                hide_window: true,
                extra_pipes: 0,
            })
        };
        let envs = match std::env::var(MODE).as_deref() {
            Ok("child") => {
                for &(name, value) in TOOLCHAIN {
                    assert_eq!(std::env::var(name)?, value);
                }
                for name in DENIED {
                    assert!(std::env::var_os(name).is_none(), "inherited {name}");
                }
                assert_eq!(std::env::var("INSTANCE_KEY")?, "selected");
                assert_eq!(std::env::var("LANG")?, "en_US.UTF-8");
                println!("provider environment checked");
                return Ok(());
            }
            Ok("parent") => {
                for name in DENIED {
                    assert_eq!(std::env::var(name)?, "ambient");
                }
                sanitized_process_env(
                    &[("INSTANCE_KEY".into(), "selected".into())],
                    &[(MODE.into(), "child".into())],
                )
            }
            _ => {
                let mut base = sanitized_process_env(
                    &[],
                    &[
                        (MODE.into(), "parent".into()),
                        ("LANG".into(), "en_US.UTF-8".into()),
                    ],
                );
                base.extend(DENIED.iter().map(|&key| (key.into(), "ambient".into())));
                for &(key, value) in TOOLCHAIN {
                    base.retain(|(name, _)| !name.eq_ignore_ascii_case(key));
                    base.push((key.into(), value.into()));
                }
                base
            }
        };
        let mut child = spawn(envs)?;
        let mut out = String::new();
        child
            .take_stdout()
            .ok_or("missing test stdout")?
            .read_to_string(&mut out)
            .await?;
        assert!(child.wait().await?.success(), "{out}");
        assert!(out.contains("provider environment checked"), "{out}");
        println!("provider environment checked");
        Ok(())
    }

    #[tokio::test]
    async fn stderr_tail_preserves_utf8_across_reads_and_wraps() {
        for text in ["中", "🚀"] {
            for offset in 0..text.len() {
                let suffix = "错".repeat((STDERR_TAIL_BYTES - text.len()) / 3);
                let padding = STDERR_TAIL_BYTES - suffix.len() - text.len() + offset;
                let end = format!("{suffix}{}", "x".repeat(padding));
                let input = format!("{}{text}{end}", "y".repeat(STDERR_TAIL_BYTES * 2 - 1));
                let expected = if offset == 0 {
                    format!("{text}{end}")
                } else {
                    end
                };
                assert_eq!(read_stderr_tail(input.as_bytes()).await, expected);
            }
        }
    }
}
