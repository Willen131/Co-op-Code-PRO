use coop_pty::{PtySessionConfig, PtySessionPool};
use std::time::Duration;

#[tokio::test]
async fn live_program_receives_probe_reply_without_a_viewer_or_replay()
-> Result<(), Box<dyn std::error::Error>> {
    let pool = PtySessionPool::default();
    let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    let config = PtySessionConfig {
        requested_shell: Some(shell.into()),
        cwd: Some(std::env::temp_dir()),
        ..Default::default()
    };
    assert_eq!(pool.open("probe", "live", config)?.shell, shell);
    let mut active = pool.subscribe_active();
    let mut activity = pool.subscribe_activity("probe", "live")?;
    // Read actual terminal input in raw mode. The command echo contains only
    // printable escapes, never the wire bytes or the success marker.
    let command = concat!(
        "node -e \"process.stdin.setRawMode(true);let r='';",
        "process.stdin.on('data',b=>{r+=b.toString('hex');",
        "if(r.length>=40){console.log('got-'+r+'!');process.exit(0)}});",
        "setTimeout(()=>{console.log('timeout-'+r);process.exit(1)},4000);",
        "process.stdout.write('\\x1b]7501;?\\x07\\x1b]7501;?\\x1b\\x5c')\"",
        " && exit 0 || exit 1\r"
    );
    pool.write_input("probe", "live", command.as_bytes())?;
    let ended = matches!(
        tokio::time::timeout(Duration::from_secs(10), active.wait_for(|n| *n == 0)).await,
        Ok(Ok(_))
    );
    let (_, history, _) = pool.subscribe_with_history("probe", "live")?;
    let code = pool.get("probe", "live").and_then(|h| h.exit_code);
    assert!(pool.shutdown_all());
    let text = String::from_utf8_lossy(&history);
    assert!(ended, "{text:?}");
    assert_eq!(code, Some(0), "{text:?}");
    assert!(
        text.contains("got-1b5d373530313b3f1b5c1b5d373530313b3f1b5c!"),
        "{text:?}"
    );
    assert!(!text.contains("\x1b]7501;?"));
    assert_eq!(activity.borrow_and_update().revision, 0);
    Ok(())
}
