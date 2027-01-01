use super::*;
use serde_json::json;

fn keys(item: Value) -> Vec<String> {
    extract(&item, false).into_keys().collect()
}

fn shell(text: &str) -> Vec<String> {
    keys(json!({"type":"command_execution","input":text,"output":"cat /output/SKILL.md"}))
}

#[test]
fn explicit_user_invocations_have_ascii_boundaries_and_keep_path_evidence() {
    let mut message = json!({
        "role":"user",
        "text":"请用$code-skeleton分析，再用/skill:Vendor:review。$HOME $12 x$not /tmp/x $foo/bar \
        [The user invoked this skill. Follow the instructions at: C:\\my skills\\demo\\SKILL.md] $demo",
        "context":{"records":[{"kind":"skill","name":"ctx"},{"kind":"file","name":"wrong"}]}
    });
    let hits = extract(&message, true);
    assert_eq!(hits["demo"].as_deref(), Some(r"C:\my skills\demo\SKILL.md"));
    assert_eq!(
        hits.into_keys().collect::<Vec<_>>(),
        ["code-skeleton", "ctx", "demo", "vendor:review"]
    );
    message["role"] = "assistant".into();
    assert!(extract(&message, true).is_empty());
}

#[test]
fn explicit_skills_can_share_builtin_names_without_counting_commands_or_paths() {
    for text in [
        "/HELP",
        "/Clear",
        "/MODEL",
        "/ReSuMe",
        "/compact",
        "see /tmp",
        "/tmp/demo/SKILL.md",
        "read /demo/SKILL.md",
        "text\n/review",
        "/技能",
        "$HOME",
    ] {
        assert!(
            extract(&json!({"role":"user","text":text}), true).is_empty(),
            "{text}"
        );
    }
    let message = json!({
        "role":"user",
        "text":" /Review 请用/Skill:vendor:Review $model $compact\n/SKILL:help /skill:Clear"
    });
    assert_eq!(
        extract(&message, true).into_keys().collect::<Vec<_>>(),
        [
            "clear",
            "compact",
            "help",
            "model",
            "review",
            "vendor:review"
        ]
    );
}

#[test]
fn context_names_follow_the_contract_and_mentions_are_not_reads() {
    let limit = format!("{}界", "🦀".repeat(127));
    let message = json!({
        "role":"user",
        "text":"[The user invoked this skill. Follow the instructions at: /demo/SKILL.md]",
        "context":{"records":[
            {"kind":"skill","name":"  中文/Équipe Review  "},
            {"kind":"skill","name":"中文/équipe review"},
            {"kind":"skill","name":"Demo"},
            {"kind":"skill","name":limit},
            {"kind":"skill","name":"🦀".repeat(128)},
            {"kind":"skill","name":"   "},
            {"kind":"mention","path":"/ignored/SKILL.md"}
        ]}
    });
    let hits = extract(&message, true);
    assert_eq!(hits.len(), 3);
    assert_eq!(hits["中文/équipe review"], None);
    assert_eq!(hits[&limit], None);
    assert_eq!(hits["demo"].as_deref(), Some("/demo/SKILL.md"));
}

#[test]
fn nested_shells_preserve_quoted_paths_and_limit_work() {
    for input in [
        r#"& 'C:\Program Files\PowerShell\pwsh.exe' -NoProfile -Command "Get-Content -LiteralPath 'C:\my skills\Demo\SKILL.md'""#,
        r#"powershell.exe -Command 'gc "C:\my skills\demo\SKILL.md"'"#,
        r#"cmd.exe /d /C type "C:\my skills\demo\SKILL.md""#,
        r#"cmd /c "type C:\skills\demo\SKILL.md""#,
        r#"bash -lc "sh -c 'cat /skills/demo/SKILL.md'""#,
        r#"zsh -lc 'cat "/my skills/demo/SKILL.md"'"#,
        r#"pwsh -c "bash -lc 'cat \"/my skills/demo/SKILL.md\"'""#,
        r#"pwsh -c "cmd /c 'sh -c \"tail /demo/SKILL.md\"'""#,
    ] {
        assert_eq!(shell(input), ["demo"], "{input}");
    }
    assert!(shell(r#"cmd /c cmd /c cmd /c cmd /c type /demo/SKILL.md"#).is_empty());
    let cmd = "cat /demo/SKILL.md";
    let padded = format!("{}{cmd}", " ".repeat(MAX_COMMAND_BYTES - cmd.len()));
    assert_eq!(shell(&padded), ["demo"]);
    assert!(shell(&format!(" {padded}")).is_empty());
}

#[test]
fn match_read_operands_and_literal_read_calls_only() {
    for read in [
        "cat",
        "get-content",
        "gc",
        "type",
        "sed -n '1,4p'",
        "head -n 2",
        "tail",
        "bat",
        "less",
        "more",
        "awk '{print $1}'",
        "nl",
    ] {
        assert_eq!(
            shell(&format!("{read} '/a b/test/Skill.md'")),
            ["test"],
            "{read}"
        );
    }
    for input in [
        r#"python -c "print(open('/a/test/SKILL.md','r').read())""#,
        r#"python3.12 -c 'print(Path("/my skills/test/SKILL.md").read_text())'"#,
        r#"node -e "console.log(require('fs').readFileSync('/test/SKILL.md','utf8'))""#,
        r#"node -p 'fs.promises.readFile("/test/SKILL.md")'"#,
    ] {
        assert_eq!(shell(input), ["test"], "{input}");
    }
    for input in [
        "echo cat /x/SKILL.md; git diff /foo/SKILL.md; rm /bar/SKILL.md",
        r#"pwsh -command "Write-Output 'cat /wrong/SKILL.md'""#,
        "cat file >/bad/SKILL.md; cat file # cat /bad/SKILL.md",
        "sed -i 's/x/y/' /bad/SKILL.md",
        r#"python -c "print('/bad/SKILL.md');open('/bad/SKILL.md','w')""#,
        r#"python -c "print(\"open('/bad/SKILL.md')\")""#,
        r#"node -e "console.log('/bad/SKILL.md');fs.writeFileSync('/bad/SKILL.md', data)""#,
        r#"node -e "console.log('cat /bad/SKILL.md')""#,
    ] {
        assert!(shell(input).is_empty(), "{input}");
    }
}

#[test]
fn python_open_requires_default_or_literal_read_mode_for_both_apis() {
    for args in [
        "",
        "'r'",
        "'rb', 0",
        "mode = 'rt'",
        "encoding='utf-8'",
        "'r', encoding='utf-8'",
    ] {
        let comma = if args.is_empty() { "" } else { ", " };
        let input = format!(
            r#"python -c "open('/direct/SKILL.md'{comma}{args}); Path('/path/SKILL.md').open({args})""#
        );
        assert_eq!(shell(&input), ["direct", "path"], "{input}");
    }
    for args in [
        "'w'",
        "'a'",
        "'x'",
        "'r+'",
        "'read'",
        "mode=flag",
        "encoding='utf-8', mode='w'",
        "encoding=get_encoding(), mode='a'",
    ] {
        let input = format!(
            r#"python -c "open('/direct/SKILL.md', {args}); Path('/path/SKILL.md').open({args})""#
        );
        assert!(shell(&input).is_empty(), "{input}");
    }
}

#[test]
fn recognize_read_aliases_and_skill_arguments_without_scanning_output() {
    assert!(
        keys(json!({"type":"dynamic_tool","toolName":"Read",
        "input":{"arguments":"output referencing /bad/SKILL.md"}}))
        .is_empty()
    );
    assert_eq!(
        keys(json!({"type":"mcp_tool_call","toolName":"tools/call",
        "input":{"name":"Read","arguments":json!({"FilePath":"/demo/SKILL.md"}).to_string()}})),
        ["demo"]
    );
    for tool in [
        "Read",
        "read_text_file",
        "client-view-file",
        "fsGet",
        "mcp__fs__fs_read_text_file",
        "open",
        "getFile",
        "fetchFile",
        "inspectFile",
        "show_file",
        "load_file",
        "cat",
    ] {
        assert_eq!(
            keys(json!({"type":"dynamic_tool","toolName":tool,
            "input":{"Arguments":{"FILE_PATH":"/demo/SKILL.md"},"output":{"path":"/bad/SKILL.md"}}})),
            ["demo"],
            "{tool}"
        );
    }
    for tool in [
        "Write",
        "Edit",
        "file_write",
        "apply_patch",
        "rm",
        "git_diff",
    ] {
        assert!(
            keys(json!({"type":"dynamic_tool","toolName":tool,"input":{"path":"/bad/SKILL.md"}}))
                .is_empty()
        );
    }
    for input in [
        json!({"skill_name":"demo"}),
        json!({"skillPath":"/demo/SKILL.md"}),
        json!({"skill_path":"/demo/SKILL.md"}),
    ] {
        assert_eq!(
            keys(json!({"type":"mcp_tool_call","toolName":"plugin__skill","input":input})),
            ["demo"]
        );
    }
}
