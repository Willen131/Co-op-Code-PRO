//! Shared preview process launch policy. Never resolve programs from the page or project directory.
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

pub fn executable() -> Option<PathBuf> {
    candidates().into_iter().next()
}

pub(super) fn candidates() -> Vec<PathBuf> {
    let paths = env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = env::split_paths(&paths)
        .filter(|p| p.is_absolute())
        .collect();
    #[cfg(windows)]
    {
        let roots: Vec<_> = [
            "ProgramFiles(x86)",
            "ProgramFiles",
            "ProgramW6432",
            "LOCALAPPDATA",
        ]
        .into_iter()
        .filter_map(env::var_os)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .collect();
        let cache = env::var_os("PLAYWRIGHT_BROWSERS_PATH").map(PathBuf::from);
        windows_candidates(&roots, &dirs, cache.as_deref())
    }
    #[cfg(not(windows))]
    on_path(&dirs)
}

#[cfg(windows)]
fn windows_candidates(roots: &[PathBuf], dirs: &[PathBuf], cache: Option<&Path>) -> Vec<PathBuf> {
    let installed = [
        r"Google\Chrome\Application\chrome.exe",
        r"Microsoft\Edge\Application\msedge.exe",
        r"Chromium\Application\chrome.exe",
        r"Chromium\Application\chromium.exe",
    ];
    let names = [
        "chrome.exe",
        "msedge.exe",
        "chromium.exe",
        "chrome-headless-shell.exe",
    ];
    let mut chromium = Vec::new();
    if let Some(root) = cache.filter(|p| p.is_absolute())
        && let Ok(entries) = root.read_dir()
    {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some((kind, revision)) = name.to_str().and_then(|s| s.split_once('-')) else {
                continue;
            };
            let Ok(revision) = revision.parse::<u32>() else {
                continue;
            };
            let paths = match kind {
                "chromium" => [r"chrome-win64\chrome.exe", r"chrome-win\chrome.exe"],
                "chromium_headless_shell" => [
                    r"chrome-headless-shell-win64\chrome-headless-shell.exe",
                    r"chrome-win\headless_shell.exe",
                ],
                _ => continue,
            };
            for path in paths {
                chromium.push((revision, entry.path().join(path)));
            }
        }
        chromium.sort_unstable_by(|a, b| b.cmp(a));
    }
    let mut seen = std::collections::HashSet::new();
    installed
        .into_iter()
        .flat_map(|name| roots.iter().map(move |dir| dir.join(name)))
        .chain(chromium.into_iter().map(|(_, path)| path))
        .chain(
            names
                .into_iter()
                .flat_map(|name| dirs.iter().map(move |dir| dir.join(name))),
        )
        .filter(|path| path.is_file() && path.canonicalize().is_ok_and(|key| seen.insert(key)))
        .collect()
}

#[cfg(not(windows))]
fn on_path(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let names = [
        "google-chrome",
        "google-chrome-stable",
        "microsoft-edge",
        "microsoft-edge-stable",
        "chromium",
        "chromium-browser",
    ];
    let mut seen = std::collections::HashSet::new();
    names
        .iter()
        .filter_map(|name| {
            let path = dirs.iter().map(|dir| dir.join(name)).find(|p| {
                p.metadata().is_ok_and(|meta| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        meta.is_file() && meta.permissions().mode() & 0o111 != 0
                    }
                    #[cfg(not(unix))]
                    meta.is_file()
                })
            })?;
            seen.insert(path.canonicalize().ok()?).then_some(path)
        })
        .collect()
}

pub fn resources() -> Result<PathBuf, &'static str> {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("resources")))
        .ok_or("Cannot locate preview resources")
}

#[cfg(all(test, windows))]
#[test]
fn installed_browsers_precede_all_distinct_path_matches() -> std::io::Result<()> {
    let root = env::temp_dir().join(format!("browser-candidates-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    let roots = [root.join("x86"), root.join("x64")];
    let dirs = [
        root.join("bin"),
        roots[0].join("Microsoft/Edge/Application"),
        root.join("other"),
    ];
    let expected = [
        roots[0].join("Google/Chrome/Application/chrome.exe"),
        dirs[1].join("msedge.exe"),
        roots[1].join("Microsoft/Edge/Application/msedge.exe"),
        roots[1].join("Chromium/Application/chrome.exe"),
        root.join(
            "chromium_headless_shell-100/chrome-headless-shell-win64/chrome-headless-shell.exe",
        ),
        root.join("chromium-99/chrome-win64/chrome.exe"),
        dirs[0].join("chrome.exe"),
        dirs[2].join("chrome.exe"),
        dirs[0].join("msedge.exe"),
        dirs[0].join("chromium.exe"),
    ];
    for path in &expected {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::File::create(path)?;
    }
    let found = windows_candidates(&roots, &dirs, Some(&root));
    std::fs::remove_dir_all(root)?;
    assert_eq!(found, expected);
    Ok(())
}

pub(super) fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear();
    for name in [
        "SystemRoot",
        "WINDIR",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "HOME",
        "LOCALAPPDATA",
        "USERPROFILE",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd
}
