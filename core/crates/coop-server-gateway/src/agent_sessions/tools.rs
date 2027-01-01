//! Inspect local provider availability for the tools-only onboarding request.
use super::*;

fn executable(path: &Path) -> bool {
    let Ok(Some(meta)) = checked(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

fn record(tools: &mut Vec<Value>, kind: &str, paths: impl IntoIterator<Item = PathBuf>) {
    let Some(path) = paths.into_iter().find(|p| executable(p)) else {
        return;
    };
    let mut tool = json!({"kind":kind,"executable":path});
    if !cfg!(windows)
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        tool["launchPath"] = json!(path);
    }
    tools.push(tool);
}

pub(super) fn inspect(profile: &Path, env: &Environment<'_>) -> Value {
    let mut tools = Vec::new();
    let path = env("PATH").unwrap_or_default();
    let mut dirs: Vec<_> = std::env::split_paths(&path)
        .filter(|p| local(p))
        .take(129)
        .collect();
    let truncated = dirs.len() > 128;
    dirs.truncate(128);
    let local_app = env("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| profile.join("AppData/Local"));
    let bin = profile.join(".local/bin");
    let suffixes: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    for (kind, name) in [
        ("claude-cli", "claude"),
        ("gemini-cli", "gemini"),
        ("agy-cli", "agy"),
    ] {
        let mut search = dirs.clone();
        if name == "claude" {
            search.insert(0, bin.clone());
            search.retain(|dir| !path_key(dir).ends_with("\\microsoft\\windowsapps"));
        }
        if name == "agy" {
            search.push(bin.clone())
        }
        if cfg!(windows) {
            if name == "claude" {
                search.push(local_app.join("Microsoft/WinGet/Links"))
            }
            if name == "agy" {
                search.push(local_app.join("Programs/Antigravity CLI/bin"))
            } else if let Some(app) = env("APPDATA") {
                search.push(PathBuf::from(app).join("npm"))
            }
        }
        record(
            &mut tools,
            kind,
            search.iter().flat_map(|dir| {
                suffixes
                    .iter()
                    .map(move |ext| dir.join(format!("{name}{ext}")))
            }),
        );
    }
    if cfg!(windows) {
        for (kind, name) in [
            ("antigravity-ide", "Antigravity IDE"),
            ("antigravity-desktop", "Antigravity"),
        ] {
            let base = local_app.join("Programs");
            record(
                &mut tools,
                kind,
                std::iter::once(base)
                    .chain(env("ProgramFiles").map(PathBuf::from))
                    .map(|dir| dir.join(name).join(format!("{name}.exe"))),
            );
        }
        record(
            &mut tools,
            "claude-desktop",
            [
                "AnthropicClaude/Claude.exe",
                "Programs/Claude/Claude.exe",
                "Microsoft/WindowsApps/Claude.exe",
            ]
            .map(|name| local_app.join(name)),
        );
    }
    let mut result =
        json!({"candidates":[],"localTools":tools,"scannedAt":timestamp(SystemTime::now())});
    if truncated {
        result["truncated"] = json!(true)
    }
    result
}
