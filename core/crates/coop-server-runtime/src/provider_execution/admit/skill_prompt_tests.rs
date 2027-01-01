use super::*;
use std::io;

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("skill-{}-{name}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn install(&self, sub: &str) -> io::Result<PathBuf> {
        let dir: PathBuf = self.0.join(sub).components().collect();
        fs::create_dir_all(&dir)?;
        let file = dir.join("SKILL.md");
        fs::write(&file, "local skill instructions")?;
        Ok(file)
    }

    fn prompt(&self, driver: &str, text: &str) -> String {
        project(text, driver, || {
            skill_roots::collections(driver, Some(&self.0), None, None)
        })
        .into_owned()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn only_one_leading_skill_uses_a_native_slash_command() -> io::Result<()> {
    let home = Home::new("native")?;
    let path = home.install("skills/audit")?;
    home.install("skills/review")?;
    for source in [
        "$audit",
        "/audit",
        "/skill:audit",
        "[$audit](coop-context://v1/skill/ctx_1)",
    ] {
        let raw = format!("{source} inspect\nsecond line");
        for (driver, first) in [
            ("pi", "/skill:audit"),
            ("claudeAgent", "/audit"),
            ("codex", "$audit"),
        ] {
            assert_eq!(
                home.prompt(driver, &raw),
                format!("{first} inspect\nsecond line")
            );
        }
    }
    let expected = format!(
        "[The user invoked this skill. Follow the instructions at: {}]",
        path.display()
    );
    for driver in [
        "opencode",
        "cursor",
        "muse",
        "grok",
        "kiro",
        "fx",
        "acpRegistry",
    ] {
        assert_eq!(
            home.prompt(driver, "$audit task"),
            format!("{expected} task")
        );
    }
    for driver in ["pi", "claudeAgent"] {
        assert_eq!(
            home.prompt(driver, "use $audit."),
            format!("use {expected}.")
        );
        assert_eq!(
            home.prompt(driver, "$audit $review")
                .matches("Follow the instructions")
                .count(),
            2
        );
    }
    assert!(
        home.prompt("claudeAgent", "$review")
            .starts_with("[The user")
    );
    assert_eq!(home.prompt("claudeAgent", "/review"), "/review");
    fs::create_dir(home.0.join("commands"))?;
    fs::write(home.0.join("commands/audit.md"), "custom command")?;
    assert_eq!(home.prompt("claudeAgent", "$audit"), expected);
    home.install("plugins/local/skills/style")?;
    assert_eq!(
        home.prompt("claudeAgent", "$local:style file"),
        "/local:style file"
    );
    assert_eq!(home.prompt("claudeAgent", "$other:style"), "$other:style");
    Ok(())
}

#[test]
fn invisible_or_invalid_references_never_trigger_a_lookup() {
    for raw in [
        "see example `$build`",
        "echo `cmd $build now`",
        "~~~sh\n$build\n~~~",
        "> $build",
        "foo$build",
        r"\$build",
        "$../build",
        "$a/b",
        "$bad:../build",
        "/compact $build",
        "[$build](https://example.com)",
        "[file](coop-context://v1/skill/id)",
        "$42",
    ] {
        let mut looked_up = false;
        assert_eq!(
            project(raw, "pi", || {
                looked_up = true;
                Vec::new()
            }),
            raw
        );
        assert!(!looked_up, "unexpected lookup for {raw}");
    }
}

#[test]
fn explicit_profile_disabled_and_ambiguous_skills_fail_closed() -> io::Result<()> {
    let home = Home::new("private")?;
    home.install("user/.agents/skills/secret")?;
    home.install("other/skills/secret")?;
    home.install("workspace/.agents/skills/duplicate")?;
    home.install("profile/skills/duplicate")?;
    for (name, header) in [
        ("hidden", "user-invocable: false"),
        ("renamed", "name: another"),
    ] {
        let file = home.install(&format!("skills/{name}"))?;
        fs::write(file, format!("---\n{header}\n---\nHidden"))?;
        let source = format!("${name}");
        assert_eq!(home.prompt("claudeAgent", &source), source);
    }
    let disabled = home.install("profile/skills/off")?;
    fs::write(disabled.with_file_name("SKILL.md.coop-disabled"), "off")?;
    let safe = home.install("profile/skills/safe")?;
    let text = "$secret $off $duplicate $safe";
    let prompt = project(text, "opencode", || {
        skill_roots::collections(
            "opencode",
            Some(&home.0.join("profile")),
            Some(&home.0.join("user")),
            Some(&home.0.join("workspace")),
        )
    });
    assert_eq!(
        prompt,
        format!("$secret $off $duplicate {}", instruction(&safe))
    );
    assert_eq!(
        instruction(Path::new("x] [<&>")),
        "[The user invoked this skill. Follow the instructions at: x&#93; &#91;&lt;&amp;&gt;]"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn directory_and_manifest_symlinks_cannot_redirect_a_prompt() -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let home = Home::new("link")?;
    let outside = home.install("other/skills/x")?;
    fs::create_dir_all(home.0.join("skills/y"))?;
    symlink(home.0.join("other/skills/x"), home.0.join("skills/x"))?;
    symlink(outside, home.0.join("skills/y/SKILL.md"))?;
    assert_eq!(home.prompt("opencode", "$x $y"), "$x $y");
    Ok(())
}
