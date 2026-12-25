use std::collections::HashSet;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use coop_sandbox::readonly_guard::{
    ReadOnlyGuard, ReadOnlyToolRequestCheckInput, ToolRequestKind, expand_home_prefix,
    extract_candidate_paths_from_tool_input, is_allowed_read_only_shell_command,
    is_blocked_read_only_path_access, is_blocked_read_only_tool_request, is_path_inside_dir,
    normalize_path_for_guard, parse_command_segments,
};
use coop_sandbox::SandboxError;

fn unique_temp_dir(label: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "coop-sandbox-rg-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn command_segment_parser_handles_operators_and_rejects_shell_metachars() {
    let segs = parse_command_segments(r#"git status 2>&1 && rg "hello \"world\"" src | head -n 5"#);
    assert_eq!(
        segs,
        Some(vec![
            vec!["git".into(), "status".into()],
            vec!["rg".into(), "hello \"world\"".into(), "src".into()],
            vec!["head".into(), "-n".into(), "5".into()],
        ])
    );

    assert_eq!(
        parse_command_segments("ls 1>&2; pwd || dir"),
        Some(vec![
            vec!["ls".into()],
            vec!["pwd".into()],
            vec!["dir".into()],
        ])
    );

    for rejected in [
        "",
        "   ",
        "ls\npwd",
        "ls `whoami`",
        "cat $(pwd)/a",
        "cat ${HOME}/a",
        "cat a > b",
        "cat < a",
        "(ls)",
        "ls & pwd",
        "cat \"unclosed",
        "ls ; ; pwd",
        "| ls",
    ] {
        assert!(
            parse_command_segments(rejected).is_none(),
            "expected command to be rejected: {rejected:?}"
        );
    }
}

#[test]
fn shell_allowlist_and_blocklist_enforce_scoped_commands() {
    for allowed in [
        "ls -la",
        "cat.exe README.md",
        "git --no-pager status --short",
        "git diff HEAD~1",
        "git log -n 5",
        "git show HEAD",
        "git rev-parse HEAD",
        "git branch --show-current",
        "rg foo src",
        "vp check",
        "vp typecheck",
        "vp run typecheck",
        "vp test run src/foo.test.ts",
        "vpr check",
        "cargo test -p coop-sandbox",
        "cargo check --workspace",
        "cargo fmt --all -- --check",
    ] {
        assert!(
            is_allowed_read_only_shell_command(allowed),
            "expected command to be allowed: {allowed}"
        );
    }

    for blocked in [
        "rm -rf /tmp/x",
        "del.exe foo.txt",
        "powershell -c ls",
        "bash -c 'ls'",
        "node -e '1+1'",
        "python3 -c 'print(1)'",
        "sed -i 's/a/b/' f",
        "npm test",
        "iex ls",
        "eval ls",
        "git checkout main",
        "git branch -D feat",
        "git diff -o out.patch",
        "git diff --output=out.patch",
        "git diff --ext-diff",
        "rg --pre=cat foo",
        "vp check --fix",
        "vp check --write",
        "vp test run -u",
        "vpr check --fix",
        "cargo fmt",
        "cargo build",
        "unknown-tool --help",
    ] {
        assert!(
            !is_allowed_read_only_shell_command(blocked),
            "expected command to be blocked: {blocked}"
        );
    }
}

#[test]
fn path_normalization_and_attachment_guard_block_globs_and_unapproved_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("attach")?;
    let attachments_dir = root.join("attachments");
    fs::create_dir_all(&attachments_dir)?;
    let approved = attachments_dir.join("approved.png");
    let secret = attachments_dir.join("secret.png");
    fs::write(&approved, b"ok")?;
    fs::write(&secret, b"nope")?;

    let norm_root = normalize_path_for_guard(&root.to_string_lossy());
    let norm_approved = normalize_path_for_guard(&approved.to_string_lossy());
    assert!(is_path_inside_dir(&norm_approved, &norm_root));

    let att_str = attachments_dir.to_string_lossy().into_owned();
    let mut allowed = HashSet::new();
    allowed.insert(approved.to_string_lossy().into_owned());

    assert!(is_blocked_read_only_path_access(&att_str, Some(&att_str), Some(&allowed)));
    assert!(is_blocked_read_only_path_access(
        &secret.to_string_lossy(),
        Some(&att_str),
        Some(&allowed)
    ));
    assert!(!is_blocked_read_only_path_access(
        &approved.to_string_lossy(),
        Some(&att_str),
        Some(&allowed)
    ));
    assert!(is_blocked_read_only_path_access(
        &format!("{}/**/*", root.to_string_lossy()),
        Some(&att_str),
        Some(&allowed)
    ));
    assert!(is_blocked_read_only_path_access(
        &format!("{}/attach*/*.png", root.to_string_lossy()),
        Some(&att_str),
        Some(&allowed)
    ));

    let home_expanded = expand_home_prefix("~/docs/a.txt");
    assert!(home_expanded.ends_with("docs\\a.txt") || home_expanded.ends_with("docs/a.txt"));

    let guard = ReadOnlyGuard::with_attachments(att_str.clone(), allowed.clone());
    assert!(guard.is_command_blocked(&format!("cat \"{}\"", secret.display())));
    assert!(!guard.is_command_blocked(&format!("cat \"{}\"", approved.display())));
    // Positional 1 of `rg` is search pattern, not path; positional 2 targeting attachments IS blocked.
    assert!(!guard.is_command_blocked("rg attachments src"));
    assert!(guard.is_command_blocked("rg needle ./attachments/secret.png"));

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn tool_request_classification_and_candidate_path_extraction_are_deny_by_default()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(ToolRequestKind::parse("file-change"), ToolRequestKind::FileChange);
    assert_eq!(ToolRequestKind::parse("file-read"), ToolRequestKind::FileRead);
    assert_eq!(
        ToolRequestKind::parse("mystery"),
        ToolRequestKind::Other("mystery".into())
    );

    let file_change = ReadOnlyToolRequestCheckInput {
        kind: "file-change".into(),
        ..Default::default()
    };
    assert!(is_blocked_read_only_tool_request(&file_change));

    let unknown_tool = ReadOnlyToolRequestCheckInput {
        kind: "custom".into(),
        tool_name: Some("write_file".into()),
        ..Default::default()
    };
    assert!(is_blocked_read_only_tool_request(&unknown_tool));

    let pure_read = ReadOnlyToolRequestCheckInput {
        kind: "custom".into(),
        tool_name: Some("Read_File".into()),
        ..Default::default()
    };
    assert!(!is_blocked_read_only_tool_request(&pure_read));

    let guard = ReadOnlyGuard::new();
    let err = guard.check_tool_request(&ReadOnlyToolRequestCheckInput {
        kind: "command".into(),
        command: Some("rm -rf .".into()),
        ..Default::default()
    });
    assert!(matches!(err, Err(SandboxError::DeniedCommand { .. })));

    let payload = serde_json::json!({
        "file_path": "/repo/a.rs",
        "nested": "{\"paths\": [\"/repo/b.rs\", \"/repo/a.rs\"], \"glob\": \"src/**/*.rs\"}"
    });
    let paths = extract_candidate_paths_from_tool_input(&payload);
    assert_eq!(paths, vec!["/repo/a.rs", "src/**/*.rs", "/repo/b.rs"]);
    Ok(())
}
