//! Editor discovery shared by the server launcher and desktop SSH links.
use std::{
    env,
    path::{Path, PathBuf},
};

const EDITORS: &[(&str, &[&str])] = &[
    ("vscode", &["code"]),
    ("vscode-insiders", &["code-insiders"]),
    ("vscodium", &["codium"]),
    ("cursor", &["cursor"]),
    ("kiro", &["kiro"]),
    ("trae", &["trae"]),
    ("antigravity", &["antigravity-ide", "agy-ide"]),
    ("zed", &["zed", "zeditor"]),
    ("idea", &["idea", "idea64"]),
    ("aqua", &["aqua", "aqua64"]),
    ("clion", &["clion", "clion64"]),
    ("datagrip", &["datagrip", "datagrip64"]),
    ("dataspell", &["dataspell", "dataspell64"]),
    ("goland", &["goland", "goland64"]),
    ("phpstorm", &["phpstorm", "phpstorm64"]),
    ("pycharm", &["pycharm", "pycharm64"]),
    ("rider", &["rider", "rider64"]),
    ("rubymine", &["rubymine", "rubymine64"]),
    ("rustrover", &["rustrover", "rustrover64"]),
    ("webstorm", &["webstorm", "webstorm64"]),
];

pub fn commands(id: &str) -> Option<&'static [&'static str]> {
    EDITORS.iter().find(|e| e.0 == id).map(|e| e.1)
}

pub fn available(remote: bool) -> Vec<&'static str> {
    EDITORS
        .iter()
        .filter(|(id, _)| !remote || !matches!(*id, "trae" | "kiro" | "antigravity"))
        .filter_map(|(id, names)| executable(names).map(|_| *id))
        .collect()
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

#[cfg(any(unix, test))]
pub(crate) fn is_zed_editor_version_output(stdout: &str) -> bool {
    let trimmed = stdout.trim_start();
    trimmed.starts_with("Zed ") || trimmed.eq_ignore_ascii_case("zed")
}

#[cfg(unix)]
fn verify_zed_binary(path: &Path) -> bool {
    let is_plain_zed = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "zed");
    if !is_plain_zed {
        return true;
    }
    std::process::Command::new(path)
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .is_some_and(|out| is_zed_editor_version_output(&String::from_utf8_lossy(&out.stdout)))
}

#[cfg(not(unix))]
fn verify_zed_binary(_path: &Path) -> bool {
    true
}

fn ordered_names<'a>(names: &'a [&'a str]) -> Vec<&'a str> {
    let mut out: Vec<&str> = names.to_vec();
    if cfg!(unix)
        && let Some(pos) = out.iter().position(|n| *n == "zeditor")
        && pos > 0
    {
        out.swap(0, pos);
    }
    out
}

#[cfg(windows)]
fn windows_gui_for_cmd(name: &str) -> Option<&'static str> {
    match name {
        "code" => Some("Code.exe"),
        "code-insiders" => Some("Code - Insiders.exe"),
        "codium" => Some("VSCodium.exe"),
        "cursor" => Some("Cursor.exe"),
        "kiro" => Some("Kiro.exe"),
        "trae" => Some("Trae.exe"),
        "antigravity-ide" | "agy-ide" => Some("Antigravity IDE.exe"),
        _ => None,
    }
}

#[cfg(windows)]
fn windows_relative_candidates(first: &str) -> &'static [&'static str] {
    match first {
        "code" => &[
            "Microsoft VS Code/Code.exe",
            "Microsoft VS Code/resources/app/bin/code.cmd",
        ],
        "code-insiders" => &[
            "Microsoft VS Code Insiders/Code - Insiders.exe",
            "Microsoft VS Code Insiders/resources/app/bin/code-insiders.cmd",
        ],
        "codium" => &[
            "VSCodium/VSCodium.exe",
            "VSCodium/resources/app/bin/codium.cmd",
        ],
        "cursor" => &[
            "cursor/Cursor.exe",
            "cursor/resources/app/bin/cursor.cmd",
        ],
        "kiro" => &["Kiro/Kiro.exe", "Kiro/resources/app/bin/kiro.cmd"],
        "trae" => &["Trae/Trae.exe", "Trae/resources/app/bin/trae.cmd"],
        // Never match Antigravity/Antigravity.exe (that is the agent binary, not the IDE).
        "antigravity-ide" | "agy-ide" => &[
            "Antigravity IDE/Antigravity IDE.exe",
            "Antigravity IDE/resources/app/bin/antigravity-ide.cmd",
        ],
        "zed" => &["Zed/Zed.exe", "Zed Preview/Zed.exe"],
        _ => &[],
    }
}

#[cfg(windows)]
fn installed_windows(names: &[&str]) -> Option<PathBuf> {
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    if let Some(ref local_dir) = local {
        let scripts = local_dir.join("JetBrains/Toolbox/scripts");
        for name in names {
            for ext in ["cmd", "exe"] {
                let candidate = scripts.join(format!("{name}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let relatives = windows_relative_candidates(names.first().copied()?);
    let roots = local
        .iter()
        .map(|d| d.join("Programs"))
        .chain(
            ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
                .into_iter()
                .filter_map(env::var_os)
                .map(PathBuf::from),
        )
        .chain(local.iter().map(|d| d.join("JetBrains/Toolbox/apps")));
    for root in roots.filter(|r| r.is_absolute()) {
        if !relatives.is_empty() {
            for rel in relatives {
                let path = root.join(rel);
                if path.is_file() {
                    return Some(path);
                }
            }
            continue;
        }
        for base in [root.join("JetBrains"), root] {
            let Ok(entries) = base.read_dir() else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry
                    .path()
                    .join("bin")
                    .join(format!("{}.exe", names.last()?));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn installed_macos(names: &[&str]) -> Option<PathBuf> {
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Some(ref h) = home {
        let scripts = h.join("Library/Application Support/JetBrains/Toolbox/scripts");
        for name in names {
            let p = scripts.join(name);
            if is_executable(&p) && verify_zed_binary(&p) {
                return Some(p);
            }
        }
    }
    let app_bins: &[(&str, &str)] = match names.first().copied()? {
        "code" => &[("Visual Studio Code.app", "Contents/Resources/app/bin/code")],
        "code-insiders" => &[("Visual Studio Code - Insiders.app", "Contents/Resources/app/bin/code-insiders")],
        "codium" => &[("VSCodium.app", "Contents/Resources/app/bin/codium")],
        "cursor" => &[("Cursor.app", "Contents/Resources/app/bin/cursor")],
        "kiro" => &[("Kiro.app", "Contents/Resources/app/bin/kiro")],
        "trae" => &[("Trae.app", "Contents/Resources/app/bin/trae")],
        "antigravity-ide" | "agy-ide" => &[("Antigravity IDE.app", "Contents/Resources/app/bin/antigravity-ide")],
        "zed" | "zeditor" => &[("Zed.app", "Contents/MacOS/cli"), ("Zed Preview.app", "Contents/MacOS/cli")],
        _ => &[],
    };
    let mut roots = vec![PathBuf::from("/Applications")];
    if let Some(ref h) = home {
        roots.push(h.join("Applications"));
    }
    for root in &roots {
        for (app, rel) in app_bins {
            let candidate = root.join(app).join(rel);
            if is_executable(&candidate) {
                return Some(candidate);
            }
        }
        if app_bins.is_empty()
            && let Ok(entries) = root.read_dir()
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("app") {
                    for name in names {
                        let bin = p.join("Contents/MacOS").join(name);
                        if is_executable(&bin) {
                            return Some(bin);
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(all(unix, not(target_os = "macos")))]
fn installed_linux(names: &[&str]) -> Option<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/snap/bin"),
    ];
    if let Some(xdg) = env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        dirs.push(xdg.join("JetBrains/Toolbox/scripts"));
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".local/share/JetBrains/Toolbox/scripts"));
    }
    for name in ordered_names(names) {
        for dir in &dirs {
            let candidate = dir.join(name);
            if is_executable(&candidate) && verify_zed_binary(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn executable(names: &[&str]) -> Option<PathBuf> {
    for name in ordered_names(names) {
        for dir in
            env::split_paths(&env::var_os("PATH").unwrap_or_default()).filter(|p| p.is_absolute())
        {
            let exe = dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
            if is_executable(&exe) && verify_zed_binary(&exe) {
                return Some(exe);
            }
            #[cfg(windows)]
            if dir.ends_with("bin") && dir.join(format!("{name}.cmd")).is_file() {
                if let Some(gui) = windows_gui_for_cmd(name) {
                    let path = dir.with_file_name(gui);
                    if path.is_file() {
                        return Some(path);
                    }
                }
                return Some(dir.join(format!("{name}.cmd")));
            }
        }
    }
    #[cfg(windows)]
    if let Some(path) = installed_windows(names) {
        return Some(path);
    }
    #[cfg(target_os = "macos")]
    if let Some(path) = installed_macos(names) {
        return Some(path);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(path) = installed_linux(names) {
        return Some(path);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zed_version_disambiguates_editor_from_openzfs_daemon() {
        assert!(is_zed_editor_version_output("Zed 0.178.0"));
        assert!(is_zed_editor_version_output("  Zed 0.180.0-pre\n"));
        assert!(!is_zed_editor_version_output("zfs-2.2.4-1"));
        assert!(!is_zed_editor_version_output("ZFS Event Daemon"));
        assert!(!is_zed_editor_version_output(""));
    }

    #[cfg(windows)]
    #[test]
    fn windows_antigravity_never_matches_agent_binary() {
        let candidates = windows_relative_candidates("antigravity-ide");
        assert!(candidates.iter().any(|c| c.contains("Antigravity IDE")));
        assert!(!candidates.contains(&"Antigravity/Antigravity.exe"));
        assert_eq!(windows_gui_for_cmd("trae"), Some("Trae.exe"));
        assert_eq!(
            windows_gui_for_cmd("antigravity-ide"),
            Some("Antigravity IDE.exe")
        );
    }
}
