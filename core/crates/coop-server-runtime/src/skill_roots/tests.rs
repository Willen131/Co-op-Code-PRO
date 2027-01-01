use super::*;
use std::io;

struct Home(PathBuf);

impl Home {
    fn new(case: &str) -> io::Result<Self> {
        let base = std::env::temp_dir().join(format!("skill-roots-{case}-{}", std::process::id()));
        fs::create_dir(&base)?;
        Ok(Self(base))
    }

    fn dir(&self, sub: &str) -> io::Result<PathBuf> {
        let path = self.0.join(sub);
        fs::create_dir_all(&path)?;
        Ok(path)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn profiles_replace_defaults_and_projects_stop_at_repository() -> io::Result<()> {
    let h = Home::new("profiles")?;
    let user = h.dir("user")?;
    let instance = h.dir("private")?;
    let cwd = h.dir("repo/sub")?;
    h.dir("repo/.git")?;
    h.dir(".agents/skills")?;
    h.dir("repo/.agents/skills")?;
    h.dir("private/skills")?;
    h.dir("private/config/skills")?;
    let drivers = [
        ("codex", ".codex", ".codex"),
        ("claudeAgent", ".claude", ".claude"),
        ("cursor", ".cursor", ".cursor"),
        ("grok", ".grok", ".grok"),
        ("fx", ".fx", ".fx"),
        ("opencode", ".config/opencode", ".opencode"),
        ("antigravity", ".gemini/config", ".gemini"),
        ("kiro", ".kiro", ".kiro"),
        ("pi", ".pi/agent", ".pi"),
        ("muse", ".muse", ".muse"),
        ("acpRegistry", ".agents", ".agents"),
    ];
    for (_, global, project) in drivers {
        h.dir(&format!("user/{global}/skills"))?;
        h.dir(&format!("repo/{project}/skills"))?;
    }
    for (kind, global, project) in drivers {
        let default = roots(kind, None, Some(&user), None);
        assert!(
            default.contains(&user.join(global).join("skills")),
            "{kind}"
        );
        let scoped = roots(kind, Some(&instance), Some(&user), Some(&cwd));
        let sub = if kind == "antigravity" {
            "config/skills"
        } else {
            "skills"
        };
        assert!(scoped.contains(&instance.join(sub)), "{kind}");
        assert!(
            scoped.contains(&h.0.join("repo").join(project).join("skills")),
            "{kind}"
        );
        assert!(!scoped.is_empty(), "{kind}");
        assert!(
            scoped
                .iter()
                .all(|p| p.starts_with(&instance) || p.starts_with(h.0.join("repo"))),
            "{kind}"
        );
        if kind != "claudeAgent" && kind != "opencode" {
            assert!(!scoped.contains(&h.0.join("repo/.claude/skills")), "{kind}");
        }
    }
    assert!(roots("unknown", Some(&instance), Some(&user), Some(&cwd)).is_empty());
    Ok(())
}

#[test]
fn plugin_layouts_are_bounded_and_namespaced() -> io::Result<()> {
    let h = Home::new("plugins")?;
    for name in [
        "one",
        "market/tool/2.0",
        "bad/level",
        "market/tool/2.0/extra",
        ".secret",
    ] {
        h.dir(&format!("plugins/cache/{name}/skills"))?;
    }
    let discovered = collections("claudeAgent", Some(&h.0), None, None);
    let mut names: Vec<_> = discovered
        .iter()
        .filter_map(|c| c.namespace.as_deref())
        .collect();
    names.sort();
    assert_eq!(names, ["one", "tool"]);
    assert!(!discovered.is_empty());
    assert!(discovered.iter().all(|c| c.scope == "plugin"));
    h.dir("plugins/local/skills")?;
    assert!(roots("cursor", Some(&h.0), None, None).contains(&h.0.join("plugins/local/skills")));
    assert!(roots("kiro", Some(&h.0), None, None).is_empty());
    Ok(())
}
