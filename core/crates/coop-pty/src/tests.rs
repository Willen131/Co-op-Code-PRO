use std::collections::BTreeMap;

use bytes::Bytes;

use crate::history::{
    BoundedTerminalHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
    MAX_HISTORY_CHUNK_BYTES, VtHistorySanitizer, sanitize_vt_history_chunk,
};
use crate::session::{
    ClosedTerminals, DEFAULT_OPEN_COLS, DEFAULT_OPEN_ROWS, PtySessionConfig, PtySessionPool,
};
use crate::shell_resolver::{
    POWERSHELL_UTF8_SETUP, ShellPlatform, resolve_shell_candidates_for_platform,
    sanitize_terminal_env,
};
use crate::window::{
    EVENT_OVERHEAD_BYTES, MAX_PENDING_BYTES, MAX_PENDING_CHUNKS, MAX_QUEUE_BYTES,
    OutputBatchQueue, OutputFlowWindow, QueuePushResult, QueuedOutputEvent,
};
use crate::PtyError;

#[test]
fn win32_shell_candidates_follow_ordered_fallback_with_utf8_setup() {
    let mut env = BTreeMap::new();
    env.insert("SystemRoot".to_string(), "C:\\Windows".to_string());
    env.insert("ComSpec".to_string(), "C:\\Custom\\cmd.exe".to_string());

    let candidates = resolve_shell_candidates_for_platform(
        Some("C:\\My Tools\\pwsh.exe"),
        Some("powershell.exe"),
        ShellPlatform::Windows,
        &env,
    );

    let shells: Vec<&str> = candidates.iter().map(|c| c.shell.as_str()).collect();
    assert_eq!(
        shells,
        vec![
            "C:\\My Tools\\pwsh.exe",
            "powershell.exe",
            "pwsh.exe",
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
            "C:\\Custom\\cmd.exe",
            "C:\\Windows\\System32\\cmd.exe",
            "cmd.exe",
        ]
    );
    assert_eq!(
        candidates[0].args,
        vec!["-NoLogo", "-NoExit", "-Command", POWERSHELL_UTF8_SETUP]
    );
    assert!(candidates[4].args.is_empty());
}

#[test]
fn unix_shell_candidates_include_flags_and_deduplicate() {
    let mut env = BTreeMap::new();
    env.insert("SHELL".to_string(), "/bin/zsh".to_string());

    let candidates =
        resolve_shell_candidates_for_platform(None, Some("/bin/zsh"), ShellPlatform::Unix, &env);

    assert_eq!(candidates[0].shell, "/bin/zsh");
    assert_eq!(candidates[0].args, vec!["-o", "nopromptsp"]);
    let bash = candidates.iter().find(|c| c.shell == "/bin/bash");
    assert_eq!(bash.map(|c| c.args.as_slice()), Some(&["--login".to_string(), "-i".to_string()][..]));
    assert!(candidates.iter().any(|c| c.shell == "/bin/sh"));
    assert_eq!(candidates.iter().filter(|c| c.shell == "/bin/zsh").count(), 1);
}

#[test]
fn sanitize_terminal_env_strips_coop_vite_and_blocklist_ci() {
    let sanitized = sanitize_terminal_env([
        ("PATH", "/usr/bin"),
        ("HOME", "/home/dev"),
        ("COOP_CODE_AUTH_TOKEN", "secret"),
        ("coop_code_home", "/tmp/home"),
        ("VITE_WS_URL", "ws://localhost"),
        ("ELECTRON_RUN_AS_NODE", "1"),
        ("electron_renderer_port", "5173"),
        ("TMUX", "/tmp/tmux"),
        ("ZELLIJ_PANE_ID", "42"),
        ("PORT", "3000"),
    ]);

    assert_eq!(sanitized.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert_eq!(sanitized.get("HOME").map(String::as_str), Some("/home/dev"));
    assert_eq!(sanitized.len(), 2);
}

#[test]
fn inherited_drive_entries_are_not_terminal_variables() {
    let env = sanitize_terminal_env([
        ("=C:", r"C:\old"),
        ("=D:", r"D:\other"),
        ("=ExitCode", "0"),
        ("", "malformed"),
        ("EXAMPLE", "left=right"),
    ]);

    assert_eq!(
        env,
        BTreeMap::from([("EXAMPLE".into(), "left=right".into())])
    );
}

#[test]
fn terminal_path_retains_only_absolute_directories() -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::env::temp_dir().join("tools with spaces");
    let path = std::env::join_paths([
        std::path::Path::new(""),
        ".".as_ref(),
        "bin".as_ref(),
        &directory,
    ])?;
    let env = crate::shell_resolver::terminal_environment(&[(
        "PATH".into(),
        path.to_string_lossy().into_owned(),
    )]);
    let result = crate::shell_resolver::env_get_ci(&env, "PATH").ok_or("missing PATH")?;
    assert_eq!(
        std::env::split_paths(result).collect::<Vec<_>>(),
        [directory]
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_path_cannot_select_a_shell_from_the_project() -> Result<(), Box<dyn std::error::Error>> {
    use crate::shell_resolver::{env_get_ci, terminal_environment, windows_executable};

    let exe = std::env::current_exe()?;
    let cwd = exe.parent().ok_or("missing test directory")?;
    let name = exe
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("missing test name")?;
    let mut env = BTreeMap::from([("Path".into(), r#";".";.\;bin;C:relative;\rooted"#.into())]);
    assert_eq!(
        windows_executable(name, cwd, &env).err().map(|e| e.kind()),
        Some(std::io::ErrorKind::NotFound)
    );
    env.insert("Path".into(), format!("\"{}\"", cwd.display()));
    assert_eq!(windows_executable(name, cwd, &env)?, exe);
    let env = terminal_environment(&[
        ("sYsTeMrOoT".into(), "bin".into()),
        ("WiNdIr".into(), ".".into()),
    ]);
    assert_eq!(
        env_get_ci(&env, "SystemRoot"),
        Some(std::env::var("SystemRoot")?.as_str())
    );
    assert_eq!(
        env_get_ci(&env, "windir"),
        std::env::var("windir").ok().as_deref()
    );
    Ok(())
}

#[test]
fn vt_sanitizer_strips_queries_and_preserves_visual_sequences() {
    let input = concat!(
        "A",
        "\x1b[31mred\x1b[0m",
        "\x1b[c",
        "\x1b[>0c",
        "\x1b[6n",
        "\x1b[10;20R",
        "\x1b[?2004$p",
        "\x1b[?2004;2$y",
        "\x1b[>q",
        "\x1b[?1u",
        "\x1b[u",
        "\x1b[2 q",
        "\x1bP$qm\x1b\\",
        "\x1bP+q544e\x1b\\",
        "\x1b]10;?\x07",
        "\x1b]11;rgb:0000/0000/0000\x1b\\",
        "\x1b]52;c;?\x07",
        "\x1b]52;c;aGVsbG8=\x07",
        "\x1b]2;My Title\x07",
        "\x1bZ",
        "B",
    );
    let cleaned = String::from_utf8_lossy(&sanitize_vt_history_chunk(input.as_bytes())).into_owned();
    assert_eq!(cleaned, "A\x1b[31mred\x1b[0m\x1b[u\x1b[2 q\x1b]2;My Title\x07B");
}

#[test]
fn vt_sanitizer_buffers_split_sequences_across_chunks() {
    let mut sanitizer = VtHistorySanitizer::new();
    let p1 = sanitizer.push(b"ok\x1b[6");
    let p2 = sanitizer.push(b"n!\x1b]52;c;?");
    let p3 = sanitizer.push(b"\x07done");
    assert_eq!(p1, b"ok");
    assert_eq!(p2, b"!");
    assert_eq!(p3, b"done");
}

#[test]
fn bounded_history_enforces_5000_lines_and_8mib_cap() {
    let mut history = BoundedTerminalHistory::default();
    assert_eq!(DEFAULT_HISTORY_LINE_LIMIT, 5_000);
    assert_eq!(DEFAULT_HISTORY_BYTE_LIMIT, 8 * 1024 * 1024);

    let mut payload = String::new();
    for i in 0..5_200 {
        payload.push_str(&format!("line-{i}\n"));
    }
    history.append(payload.as_bytes());
    assert_eq!(history.line_count(), 5_000);
    let text = history.snapshot_lossy_string();
    assert!(!text.contains("line-0\n"));
    assert!(text.contains("line-200\n"));
    assert!(text.ends_with("line-5199\n"));

    let mut big = BoundedTerminalHistory::default();
    let line = format!("{}\n", "x".repeat(MAX_HISTORY_CHUNK_BYTES));
    for _ in 0..600 {
        big.append(line.as_bytes());
    }
    assert!(big.byte_len() <= DEFAULT_HISTORY_BYTE_LIMIT);
    assert!(big.chunk_count() > 0);
}

#[test]
fn output_flow_window_blocks_on_chunks_and_bytes_then_wakes_on_ack() {
    let mut win = OutputFlowWindow::new();
    assert_eq!(MAX_PENDING_CHUNKS, 8);
    assert_eq!(MAX_PENDING_BYTES, 64 * 1024);
    assert_eq!(EVENT_OVERHEAD_BYTES, 128);

    for _ in 0..7 {
        assert!(win.record_sent(1));
        assert!(win.can_emit());
    }
    assert!(!win.record_sent(1));
    assert!(!win.can_emit());
    assert!(win.ack_one());
    assert!(win.can_emit());

    win.reset();
    // 10 KiB + 70 KiB: first ack leaves window full (70 KiB + overhead >= 64 KiB).
    assert!(win.record_sent(10 * 1024));
    assert!(!win.record_sent(70 * 1024));
    assert!(!win.ack_one());
    assert!(win.is_full());
    assert!(win.ack_one());
    assert!(win.can_emit());
}

#[test]
fn output_batch_queue_exempts_oversized_head_and_detects_overflow() {
    let mut queue = OutputBatchQueue::new();
    let huge = Bytes::from(vec![b'a'; MAX_QUEUE_BYTES + 1024]);
    assert!(matches!(
        queue.push(QueuedOutputEvent::Lifecycle(huge)),
        QueuePushResult::Enqueued { urgent: true }
    ));
    assert!(matches!(
        queue.push(QueuedOutputEvent::Output(Bytes::from_static(b"x"))),
        QueuePushResult::Enqueued { .. }
    ));
    let overflow = queue.push(QueuedOutputEvent::Output(Bytes::from(vec![b'b'; MAX_QUEUE_BYTES])));
    assert_eq!(overflow, QueuePushResult::Overflowed);
    assert!(queue.is_empty());
}

#[test]
fn closed_terminals_and_pool_prevent_respawn_after_close() {
    let mut closed = ClosedTerminals::new(2);
    closed.add("t1", "a");
    closed.add("t1", "b");
    assert!(closed.has("t1", "a"));
    closed.add("t1", "c");
    assert!(!closed.has("t1", "a"));
    assert!(closed.has("t1", "c"));
    closed.mark_thread_deleted("t1");
    assert!(closed.has("t1", "any-terminal"));

    let pool = PtySessionPool::default();
    let cfg = PtySessionConfig {
        cols: DEFAULT_OPEN_COLS,
        rows: DEFAULT_OPEN_ROWS,
        ..PtySessionConfig::default()
    };
    assert!(pool.close("thread-1", "term-1").is_ok());
    assert!(pool.is_closed_tombstone("thread-1", "term-1"));
    let err = pool.open("thread-1", "term-1", cfg.clone());
    assert!(matches!(err, Err(PtyError::ClosedTombstone { .. })));

    let invalid = PtySessionConfig { cols: 0, ..cfg };
    assert!(matches!(
        pool.open("thread-2", "term-2", invalid),
        Err(PtyError::InvalidDimensions { .. })
    ));
}

#[tokio::test]
async fn natural_exit_drains_output_and_closes_even_with_retained_history() -> Result<(), Box<dyn std::error::Error>> {
    let pool = PtySessionPool::default();
    let config = PtySessionConfig {
        configured_shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
        ..Default::default()
    };
    pool.open("test", "exit", config)?;
    let mut output = pool.subscribe_output("test", "exit")?;
    pool.write_input("test", "exit", b"echo exit-marker\rexit 37\r")?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while output.recv().await.is_ok() {}
    }).await;
    let handle = pool.get("test", "exit");
    let history = pool.history_snapshot("test", "exit")?;
    pool.close("test", "exit")?;
    assert!(result.is_ok(), "output never closed, handle = {handle:?}, output = {:?}", String::from_utf8_lossy(&history));
    assert_eq!(handle.and_then(|h| h.exit_code), Some(37));
    assert!(String::from_utf8_lossy(&history).contains("exit-marker"));
    Ok(())
}
