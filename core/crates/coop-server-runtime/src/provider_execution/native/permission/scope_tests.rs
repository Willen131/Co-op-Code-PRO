use super::*;
use crate::provider_execution::tests::{TestResult, fixture};
use acp::AcpPermissionDisposition::{Allow, Ask, Deny};
use std::{fs, path::Path};

async fn check(
    root: &Path,
    mode: RuntimeMode,
    read_only: bool,
    tool: Value,
) -> acp::AcpPermissionDisposition {
    let profile = review::Profile {
        driver: "kiro",
        home: Some(&root.join("instance")),
        user: Some(root.join("user")),
    };
    review::decide(
        mode,
        read_only,
        &root.join("workspace").to_string_lossy(),
        profile,
        &json!({"toolCall":tool}),
    )
    .await
}

#[tokio::test]
async fn every_nested_path_is_checked_even_after_a_safe_location() -> TestResult {
    let (dir, _sink) = fixture()?;
    fs::create_dir(dir.0.join("workspace"))?;
    for key in [
        "PaTh",
        "TargetFile",
        "AbsolutePath",
        "FileName",
        "Cwd",
        "WorkingDirectory",
        "OldPath",
        "NewPath",
        "skillPath",
        "skill_path",
        "relativePath",
        "uri",
        "file_path",
    ] {
        let mut tool =
            json!({"kind":"read","locations":[{"Path":"notes.txt"}],"rawInput":{"deep":[{}]}});
        tool["rawInput"]["deep"][0][key] = json!("../escape");
        assert_eq!(
            check(&dir.0, RuntimeMode::Auto, false, tool.clone()).await,
            Deny,
            "{key}"
        );
        assert_eq!(
            check(&dir.0, RuntimeMode::FullAccess, true, tool).await,
            Deny,
            "{key}"
        );
    }
    for path in [
        "..",
        "a/../b",
        r"a\..\b",
        "C:foo",
        r"\\server\share",
        "foo:stream",
        "foo./file",
        "x /file",
        "foo\tbar",
        "~/x",
        "$HOME/file",
        "%TEMP%/file",
        "file:///file",
        "https://example.org",
        "dir/.env.prod",
        ".SSH/config",
        ".AWS/config",
        "private/credentials.json",
        "auth.json",
    ] {
        let tool = json!({"kind":"read","rawInput":{"nested":[{"paths":["safe",path]}]}});
        assert_eq!(
            check(&dir.0, RuntimeMode::AutoAcceptEdits, true, tool).await,
            Deny,
            "{path}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn instance_skill_resources_require_a_manifest_and_pure_arguments() -> TestResult {
    let (dir, _sink) = fixture()?;
    let root = &dir.0;
    fs::create_dir(root.join("workspace"))?;
    let skill = root.join("instance/skills/测试");
    fs::create_dir_all(skill.join("references"))?;
    let file = skill.join("references/说明.md");
    fs::write(&file, "doc")?;
    let read = json!({"kind":"read","rawInput":{"AbsolutePath":file}});
    let activate =
        json!({"kind":"other","toolName":"ActivateSkill","rawInput":{"skill_path":skill}});
    assert_eq!(
        check(root, RuntimeMode::Auto, false, read.clone()).await,
        Deny
    );
    fs::write(skill.join("SKILL.md"), "test")?;
    let disabled = skill.join("SKILL.md.coop-disabled");
    fs::write(&disabled, "")?;
    assert_eq!(
        check(root, RuntimeMode::Auto, false, read.clone()).await,
        Deny
    );
    fs::remove_file(disabled)?;
    let view = json!({"kind":"other","toolName":"view_file","rawInput":{"targetFile":file}});
    for mode in [RuntimeMode::Auto, RuntimeMode::AutoAcceptEdits] {
        for tool in [read.clone(), activate.clone(), view.clone()] {
            for readonly in [true, false] {
                assert_eq!(check(root, mode, readonly, tool.clone()).await, Allow);
                for key in [
                    "CommandLine",
                    "eXecute",
                    "write",
                    "Edits",
                    "patch",
                    "content",
                    "args",
                ] {
                    let mut unsafe_tool = tool.clone();
                    unsafe_tool["rawInput"]["extra"] = json!([{}]);
                    unsafe_tool["rawInput"]["extra"][0][key] = json!("payload");
                    assert_eq!(
                        check(root, mode, readonly, unsafe_tool).await,
                        Deny,
                        "{key}"
                    );
                }
            }
        }
    }
    assert_eq!(
        check(root, RuntimeMode::ApprovalRequired, true, activate.clone()).await,
        Ask
    );
    let mut explicit = read.clone();
    explicit["_meta"] = json!({"requiresReview":true});
    assert_eq!(check(root, RuntimeMode::Auto, true, explicit).await, Ask);
    let other = root.join("user/.kiro/skills/other/SKILL.md");
    fs::create_dir_all(root.join("user/.kiro/skills/other"))?;
    fs::write(&other, "other")?;
    fs::write(skill.join(".env"), "private")?;
    for tool in [
        json!({"kind":"read","rawInput":{"Path":other}}),
        json!({"kind":"read","rawInput":{"Path":skill.join(".env")}}),
        json!({"kind":"read","rawInput":{"Path":skill.join("absent")}}),
        json!({"kind":"read","toolName":"run_shell","rawInput":{"Path":file}}),
        json!({"kind":"read","rawInput":{"Path":file,"nested":[{"mode":"WRITE"}]}}),
        json!({"kind":"read","toolName":"MCP__host__read","rawInput":{"Path":file}}),
        json!({"kind":"read","title":"mcp_read","rawInput":{"Path":file}}),
        json!({"kind":"read","rawInput":{"Path":file,"_meta":{"toolName":"mcp_remote"}}}),
        json!({"kind":"other","toolName":"Skill","rawInput":{"name":"test"}}),
        json!({"kind":"other","toolName":"Skill","rawInput":{"skillPath":"notes.txt"}}),
    ] {
        assert_eq!(
            check(root, RuntimeMode::Auto, false, tool.clone()).await,
            Deny
        );
        assert_eq!(check(root, RuntimeMode::FullAccess, true, tool).await, Deny);
    }
    #[cfg(windows)]
    {
        let actual = file.canonicalize()?;
        for path in [
            actual.to_string_lossy().to_string(),
            file.to_string_lossy()
                .to_ascii_lowercase()
                .replace(r"\skills\", "/skills/"),
        ] {
            let tool = json!({"kind":"read","rawInput":{"Path":path}});
            assert_eq!(check(root, RuntimeMode::Auto, true, tool).await, Allow);
        }
    }
    Ok(())
}

#[tokio::test]
async fn managed_skill_reads_require_an_intact_mount_and_never_grant_the_source() -> TestResult {
    let (dir, _sink) = fixture()?;
    let workspace = dir.0.join("workspace");
    let profile = dir.0.join("instance");
    let source = dir.0.join(".gemini/config/skills");
    fs::create_dir(&workspace)?;
    fs::create_dir_all(source.join("audit"))?;
    fs::write(source.join("audit/SKILL.md"), "instructions")?;
    let managed = coop_sandbox::ManagedSkills::Antigravity;
    managed.prepare_from(&dir.0, &profile)?;
    let mount = profile.join("config/skills/audit/SKILL.md");
    let snapshot = profile.join(".coop-managed-skills/gemini/audit/SKILL.md");
    let read = async |path: &Path| {
        review::decide(
            RuntimeMode::Auto,
            true,
            &workspace.to_string_lossy(),
            review::Profile {
                driver: "antigravity",
                home: Some(&profile),
                user: None,
            },
            &json!({"toolCall":{"kind":"read","rawInput":{"AbsolutePath":path}}}),
        )
        .await
    };
    assert_eq!(read(&mount).await, Allow);
    assert_eq!(read(&snapshot).await, Allow);
    assert_eq!(read(&source.join("audit/SKILL.md")).await, Deny);
    managed.detach(&profile)?;
    assert!(snapshot.is_file());
    assert_eq!(read(&snapshot).await, Deny);
    fs::remove_dir_all(source)?;
    managed.prepare_from(&dir.0, &profile)?;
    Ok(())
}

#[tokio::test]
async fn directory_links_cannot_escape_the_workspace_or_skill() -> TestResult {
    let (dir, _sink) = fixture()?;
    let skill = dir.0.join("instance/skills/docs");
    let workspace = dir.0.join("workspace");
    let outside = dir.0.join("outside");
    fs::create_dir_all(&skill)?;
    fs::create_dir(&workspace)?;
    fs::create_dir(&outside)?;
    fs::write(skill.join("SKILL.md"), "ok")?;
    fs::write(outside.join("SKILL.md"), "outside")?;
    for base in [&workspace, &skill] {
        let link = base.join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link)?;
        #[cfg(windows)]
        assert!(std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "New-Item -ItemType Junction -Path $env:LINK -Target $env:DEST -ErrorAction Stop | Out-Null"])
            .env("LINK", &link).env("DEST", &outside).status()?.success());
        let tool = json!({"kind":"read","rawInput":{"Path":link.join("SKILL.md")}});
        assert_eq!(check(&dir.0, RuntimeMode::Auto, true, tool).await, Deny);
    }
    Ok(())
}
