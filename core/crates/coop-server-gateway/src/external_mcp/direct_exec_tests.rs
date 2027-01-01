use super::*;

#[test]
fn direct_child_drops_internal_and_credential_variables() {
    let keys = "COOP_EXTERNAL_MCP_TOKEN coop_desktop_bootstrap_secret COOP_PIPE_0 \
        OPENAI_API_KEY AWS_SECRET_ACCESS_KEY GitHub_Token DATABASE_URL PGPASSFILE SSH_AUTH_SOCK \
        CARGO_REGISTRY_TOKEN CARGO_REGISTRIES_PRIVATE_TOKEN SCCACHE_SECRET NODE_OPTIONS \
        NPM_TOKEN HTTP_PROXY HTTPS_PROXY APPDATA_SECRET RUSTUP_HOME_TOKEN";
    for key in keys.split_whitespace() {
        assert!(!inherit(OsStr::new(key)));
    }
    for key in "PATH AppData LOCALAPPDATA CARGO_HOME RUSTUP_HOME CARGO_BUILD_JOBS SCCACHE_DIR \
        SCCACHE_CACHE_SIZE RUSTC_WRAPPER SYSTEMDRIVE PROGRAMFILES PROGRAMFILES(X86) \
        COMMONPROGRAMFILES PROGRAMDATA USERNAME OS PROCESSOR_ARCHITECTURE NUMBER_OF_PROCESSORS \
        GOPATH XDG_CONFIG_HOME XDG_CACHE_HOME XDG_DATA_HOME"
        .split_whitespace()
    {
        assert!(inherit(OsStr::new(key)), "missing {key}");
    }
}

#[test]
fn tail_preserves_head_and_never_replays_consumed_bytes() {
    let mut tail = Tail::default();
    let mut raw = String::new();
    tail.append(b"read-once");
    assert_eq!(tail.take(false, &mut raw), "read-once");
    tail.append(&vec![b'x'; 5 * 1024 * 1024]);
    tail.append(b"last");
    raw.clear();
    let fresh = tail.take(false, &mut raw);
    assert!(raw.starts_with("read-once") && raw.ends_with("last"));
    assert!(fresh.starts_with('x') && fresh.ends_with("last"));
    assert!(fresh.len() <= 4 * 1024 * 1024 + PREVIEW);
    assert!(tail.take(true, &mut String::new()).is_empty());
}

#[tokio::test]
async fn guarded_spawn_keeps_toolchain_and_clears_ambient_secrets()
-> Result<(), Box<dyn std::error::Error>> {
    // Re-enter this test with synthetic ambient credentials, without mutating
    // the process environment of other tests.
    if std::env::var_os(ENV_FIXTURE).is_some() {
        return inspect_guarded_environment().await;
    }
    let mut fixture = coop_process_guard::silent_command(std::env::current_exe()?);
    let result = fixture
            .args(["--exact", "external_mcp::tools_direct_exec::tests::guarded_spawn_keeps_toolchain_and_clears_ambient_secrets", "--nocapture"])
            .env_clear()
            .envs(coop_server_runtime::provider_execution::base_process_environment())
            .env(ENV_FIXTURE, "fixture")
            .env("APPDATA", std::env::temp_dir().join("roaming"))
            .env("CARGO_BUILD_JOBS", "3")
            .env("GOPATH", "fixture-go")
            .env("PROGRAMFILES(X86)", "fixture-tools")
            .env("RUSTC_WRAPPER", "other-wrapper.exe")
            .env("CARGO_REGISTRY_TOKEN", "fixture")
            .env("OPENAI_API_KEY", "fixture")
            .env("HTTP_PROXY", "fixture")
            .output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("checked Direct environment"));
    Ok(())
}

const ENV_FIXTURE: &str = "COOP_DIRECT_ENV_FIXTURE";

async fn inspect_guarded_environment() -> Result<(), Box<dyn std::error::Error>> {
    let command = if cfg!(windows) { "set" } else { "env" };
    let mut child = spawn(invocation(command, None)?, std::env::temp_dir())?;
    let mut bytes = Vec::new();
    child
        .take_stdout()
        .ok_or("no stdout")?
        .read_to_end(&mut bytes)
        .await?;
    assert!(child.wait().await?.success());
    let vars = String::from_utf8_lossy(&bytes).to_ascii_uppercase();
    assert!(
        vars.lines()
            .any(|s| s.starts_with("APPDATA=") && s.ends_with("ROAMING"))
    );
    assert!(vars.lines().any(|s| s == "CARGO_BUILD_JOBS=3"));
    assert!(vars.lines().any(|s| s == "GOPATH=FIXTURE-GO"));
    #[cfg(windows)]
    assert!(vars.lines().any(|s| s == "PROGRAMFILES(X86)=FIXTURE-TOOLS"));
    for key in [
        ENV_FIXTURE,
        "RUSTC_WRAPPER",
        "CARGO_REGISTRY_TOKEN",
        "OPENAI_API_KEY",
        "HTTP_PROXY",
    ] {
        assert!(
            !vars.lines().any(|s| s.starts_with(&format!("{key}="))),
            "inherited {key}"
        );
    }
    println!("checked Direct environment");
    Ok(())
}

#[test]
fn tail_wrap_and_card_respect_utf8_boundaries() {
    let mut tail = Tail::default();
    let mut raw = String::new();
    tail.append(&vec![b'a'; PREVIEW - 1]);
    for chunk in "测🌍".repeat(650_000).as_bytes().chunks(8192) {
        tail.append(chunk);
    }
    tail.append(&"🌍".as_bytes()[..3]);
    assert!(!tail.display(false).contains('�'));
    let text = tail.take(false, &mut raw);
    assert!(!text.contains('�') && text.ends_with("测🌍"));
    assert_eq!(text, raw);
    tail.append(&"🌍".as_bytes()[3..]);
    assert_eq!(tail.take(false, &mut String::new()), "🌍");
    tail.append(&vec![b'z'; 8192]);
    assert_eq!(tail.take(true, &mut String::new()), "z".repeat(8192));
}

#[test]
fn exact_expansion() -> Result<(), Box<dyn std::error::Error>> {
    let diet = OutputDietStore::default();
    let owner = ThreadId::new("owner")?;
    let (id, _) = diet.store_snapshot(&owner, "one\n测\r\nthree");
    let args = json!({"dietRef":id,"startLine":2,"grep":"测","maxBytes":3});
    assert!(expand(&diet, ThreadId::new("other")?, args.clone()).is_err());
    assert_eq!(expand(&diet, owner, args)?["text"], "测");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn poll_coalesces_unread_and_new_output_until_deadline_or_done() -> std::io::Result<()> {
    let job = CommandState::new(String::new(), CancellationToken::new());
    let start = Instant::now();
    let deadline = start + Duration::from_secs(15);
    let (_, _, result) = tokio::join!(
        biased;
        job.wait_for_poll(deadline),
        job.activity_changed.notified(),
        job.capture(&b"first"[..], false),
    );
    result?;
    assert_eq!(start.elapsed(), Duration::from_millis(120));

    // The signal was consumed but both streams still have unread bytes.
    job.capture(&b"second"[..], true).await?;
    let short = Instant::now() + Duration::from_millis(25);
    job.wait_for_poll(short).await;
    assert_eq!(Instant::now(), short);
    let before = Instant::now();
    job.wait_for_poll(deadline).await;
    assert_eq!(before.elapsed(), Duration::from_millis(120));

    let before = Instant::now();
    tokio::join!(biased; job.wait_for_poll(deadline), async { job.done.cancel() });
    assert_eq!(Instant::now(), before);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn poll_waits_for_fresh_bytes_after_draining() -> Result<(), Box<dyn std::error::Error>> {
    let job = CommandState::new(String::new(), CancellationToken::new());
    let diet = OutputDietStore::default();
    let owner = ThreadId::new("owner")?;
    job.capture(&"测".as_bytes()[..2], true).await?;
    assert_eq!(job.response(&diet, &owner)["stderr"], "");
    let deadline = Instant::now() + Duration::from_secs(1);
    job.wait_for_poll(deadline).await;
    assert_eq!(Instant::now(), deadline);
    job.capture(&"测".as_bytes()[2..], true).await?;
    assert_eq!(job.response(&diet, &owner)["stderr"], "测");
    let deadline = Instant::now() + Duration::from_secs(1);
    job.wait_for_poll(deadline).await;
    assert_eq!(Instant::now(), deadline);
    Ok(())
}

#[test]
fn incremental_utf8_and_diagnostic_preview() {
    let mut tail = Tail::default();
    let mut raw = String::new();
    let bytes = "测".as_bytes();
    tail.append(&bytes[..2]);
    assert_eq!(tail.take(false, &mut raw), "");
    tail.append(&bytes[2..]);
    assert_eq!(tail.take(false, &mut raw), "测");
    assert!(preview(&"\0".repeat(PREVIEW * 2)).is_empty());
    assert_eq!(preview("10%\r90%\rdone\n"), "done\n");
    let noise = "Compiling crate\n".repeat(1000);
    assert_eq!(preview(&noise), "Compiling crate\n");
    let text =
        format!("\x1b[32mhead\x1b[0m\r\n{noise}error: FAILED\npanicked: assertion failed\nend");
    let folded = preview(&text);
    assert!(folded.len() <= PREVIEW && !folded.contains(['\r', '\x1b']));
    assert!(folded.contains("error: FAILED\npanicked: assertion failed"));
    assert!(folded.starts_with("head") && folded.ends_with("end"));
    let long = "测".repeat(PREVIEW);
    let folded = preview(&format!("{long}err\nFAILED\n{long}"));
    assert!(folded.len() <= PREVIEW && folded.contains("FAILED"));
}
