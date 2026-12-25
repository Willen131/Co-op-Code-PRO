//! Shared preview process launch policy. Never resolve programs from the page or project directory.
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn on_path(names: &[&str]) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|p| p.is_absolute())
        .flat_map(|p| names.iter().map(move |name| p.join(name)))
        .find(|p| p.is_file())
}

pub fn executable() -> Option<PathBuf> {
    if cfg!(windows) {
        let roots = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"];
        for name in [
            "Microsoft/Edge/Application/msedge.exe",
            "Google/Chrome/Application/chrome.exe",
            "Chromium/Application/chrome.exe",
        ] {
            for root in roots.iter().filter_map(env::var_os).map(PathBuf::from) {
                let path = root.join(name);
                if path.is_absolute() && path.is_file() {
                    return Some(path);
                }
            }
        }
        on_path(&["msedge.exe", "chrome.exe", "chromium.exe"])
    } else {
        on_path(&[
            "microsoft-edge",
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
        ])
    }
}

pub fn resources() -> Result<PathBuf, &'static str> {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join("resources")))
        .ok_or("Cannot locate preview resources")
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
