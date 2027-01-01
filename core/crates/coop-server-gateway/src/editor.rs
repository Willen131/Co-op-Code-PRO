//! Resolve local editor launch requests from authenticated shell clients.
//! Only fixed executable names, absolute local paths and separate argv entries.

use crate::GatewayError;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}

type LineColumn = (u32, Option<u32>);

fn position<'a>(
    path: &'a str,
    pos: Option<&Value>,
) -> Result<(&'a str, Option<LineColumn>), GatewayError> {
    if let Some(pos) = pos {
        let obj = pos
            .as_object()
            .ok_or_else(|| bad("expected a position object"))?;
        let number = |key: &str| {
            obj.get(key)
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .filter(|n| *n > 0)
                        .ok_or_else(|| bad("invalid editor position"))
                })
                .transpose()
        };
        let (line, col) = (number("line")?, number("column")?);
        return Ok((path, line.map(|n| (n, col))));
    }
    let split = |s: &'a str| {
        let (base, num) = s.rsplit_once(':')?;
        Some((base, num.parse::<u32>().ok()?))
    };
    Ok(match split(path) {
        Some((base, n)) => match split(base) {
            Some((file, line)) => (file, Some((line, Some(n)))),
            None => (base, Some((n, None))),
        },
        None => (path, None),
    })
}

fn expand_home(path: &str) -> Result<String, GatewayError> {
    if path == "~" || path.starts_with("~/") || (cfg!(windows) && path.starts_with("~\\")) {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| bad("home directory unavailable"))?;
        if path.len() == 1 {
            return Ok(home.display().to_string());
        }
        let rest = &path[2..];
        return Ok(home.join(rest).display().to_string());
    }
    Ok(path.to_owned())
}

fn local(path: &str) -> Result<&str, GatewayError> {
    if !Path::new(path).is_absolute()
        || path.starts_with("//")
        || path.starts_with(r"\\")
        || path.contains('\0')
        || (cfg!(windows)
            && (path.contains('"')
                || path.as_bytes().get(1) != Some(&b':')
                || path.get(2..).is_none_or(|s| s.contains(':'))))
    {
        return Err(bad("expected an absolute local path"));
    }
    Ok(path)
}

fn editor_args(
    id: &str,
    path: &str,
    dir: bool,
    root: Option<&str>,
    pos: Option<(u32, Option<u32>)>,
) -> Result<(&'static [&'static str], Vec<String>), GatewayError> {
    let mut args = Vec::<String>::new();
    let commands =
        coop_server_runtime::editors::commands(id).ok_or_else(|| bad("unknown editor"))?;
    match id {
        "cursor" => args.push("--classic".into()),
        "kiro" => args.push("ide".into()),
        "vscode" | "vscode-insiders" | "vscodium" | "trae" | "antigravity" | "zed" => {}
        _ => {
            if let Some((line, col)) = pos {
                if let Some(root) = root {
                    args.push(root.into())
                }
                args.extend(["--line".into(), line.to_string()]);
                if let Some(c) = col {
                    args.extend(["--column".into(), c.saturating_sub(1).to_string()]);
                }
            }
            args.push(path.into());
            return Ok((commands, args));
        }
    };
    if dir && id != "zed" {
        args.extend(["--new-window".into(), path.into()]);
    } else if let Some((line, col)) = pos {
        if id != "zed" {
            args.push("--goto".into())
        }
        args.push(match col {
            Some(c) => format!("{path}:{line}:{c}"),
            None => format!("{path}:{line}"),
        });
    } else {
        args.push(path.into())
    }
    Ok((commands, args))
}

pub(crate) fn file_manager_available() -> bool {
    #[cfg(windows)]
    {
        std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .is_some_and(|d| d.is_absolute() && d.join("explorer.exe").is_file())
    }
    #[cfg(target_os = "macos")]
    {
        coop_server_runtime::editors::executable(&["open"]).is_some()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let has_gui = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        has_gui && coop_server_runtime::editors::executable(&["xdg-open"]).is_some()
    }
}

pub(crate) fn reveal_in_file_manager_kind() -> Option<&'static str> {
    if !file_manager_available() {
        return None;
    }
    if cfg!(windows) {
        Some("file-explorer")
    } else if cfg!(target_os = "macos") {
        Some("finder")
    } else {
        Some("files")
    }
}

fn is_direct_kiro_gui_exe(exe: &Path) -> bool {
    #[cfg(windows)]
    {
        exe.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    }
    #[cfg(target_os = "macos")]
    {
        exe.to_string_lossy().contains(".app/Contents/MacOS/")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = exe;
        false
    }
}

pub(crate) fn available() -> Vec<&'static str> {
    let mut editors = coop_server_runtime::editors::available(false);
    if file_manager_available() {
        editors.push("file-manager");
    }
    editors
}

fn executable(names: &[&str]) -> Result<PathBuf, GatewayError> {
    coop_server_runtime::editors::executable(names).ok_or_else(|| {
        GatewayError::ServiceUnavailable {
            reason: "editor executable unavailable".into(),
        }
    })
}

#[cfg(windows)]
fn explorer_argument(file: &str, dir: bool, reveal: bool) -> Result<String, GatewayError> {
    coop_primitives::paths::explorer_path_argument(file, !dir || reveal)
        .ok_or_else(|| bad("expected an absolute local path"))
}

pub(crate) async fn launch(v: &Value) -> Result<(), GatewayError> {
    let id = v["editor"].as_str().ok_or_else(|| bad("missing editor"))?;
    let raw_cwd = v["cwd"].as_str().ok_or_else(|| bad("missing cwd"))?.trim();
    let (raw_file, pos) = position(raw_cwd, v.get("position"))?;
    let expanded_file = expand_home(raw_file)?;
    let file = local(&expanded_file)?;
    let expanded_root = v
        .get("projectRoot")
        .map(|x| {
            let s = x.as_str().ok_or_else(|| bad("invalid project root"))?;
            let exp = expand_home(s.trim())?;
            let _ = local(&exp)?;
            Ok::<_, GatewayError>(exp)
        })
        .transpose()?;
    let root = expanded_root.as_deref();
    let reveal = v
        .get("reveal")
        .map(|x| x.as_bool().ok_or_else(|| bad("invalid reveal")))
        .transpose()?
        .unwrap_or(false);
    let dir = tokio::fs::metadata(file)
        .await
        .map_err(|_| bad("editor target unavailable"))?
        .is_dir();
    #[cfg(windows)]
    let mut explorer_raw = None;
    let (exe, args) = if id == "file-manager" {
        #[cfg(windows)]
        {
            explorer_raw = Some(explorer_argument(file, dir, reveal)?);
            let windows = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .filter(|d| d.is_absolute())
                .ok_or_else(|| bad("Windows directory unavailable"))?;
            (windows.join("explorer.exe"), Vec::new())
        }
        #[cfg(not(windows))]
        {
            let mut args = Vec::new();
            if cfg!(target_os = "macos") && reveal {
                args.push(String::from("-R"));
            }
            let item = Path::new(file);
            let parent = item.parent().unwrap_or(item);
            args.push(if !cfg!(target_os = "macos") && (reveal || !dir) {
                parent.to_string_lossy().into_owned()
            } else {
                file.into()
            });
            (
                executable(if cfg!(target_os = "macos") {
                    &["open"]
                } else {
                    &["xdg-open"]
                })?,
                args,
            )
        }
    } else {
        if reveal {
            return Err(bad("reveal requires file-manager"));
        }
        let (commands, mut args) = editor_args(id, file, dir, root, pos)?;
        let exe = tokio::task::spawn_blocking(move || executable(commands))
            .await
            .map_err(|_| bad("editor resolution failed"))??;
        if id == "kiro"
            && is_direct_kiro_gui_exe(&exe)
            && args.first().map(String::as_str) == Some("ide")
        {
            args.remove(0);
        }
        (exe, args)
    };
    let mut std_cmd = std::process::Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        std_cmd.creation_flags(0x08000000);
        if let Some(raw) = explorer_raw {
            std_cmd.raw_arg(raw);
        }
    }
    std_cmd.args(args);
    let mut cmd = tokio::process::Command::from(std_cmd);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| GatewayError::Internal {
            reason: "editor launch failed".into(),
        })?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(windows)]
    #[test]
    fn explorer_quotes_native_directory_and_selection_paths() -> Result<(), GatewayError> {
        let dir = r"F:/项目,docs\A & B";
        assert_eq!(
            explorer_argument(dir, true, false)?,
            r#""F:\项目,docs\A & B""#
        );
        assert_eq!(
            explorer_argument(dir, true, true)?,
            r#"/select,"F:\项目,docs\A & B""#
        );
        assert_eq!(
            explorer_argument("F:/a,b/file.txt", false, false)?,
            r#"/select,"F:\a,b\file.txt""#
        );
        assert_eq!(explorer_argument("C:/", true, false)?, r#""C:\\""#);
        assert_eq!(
            explorer_argument("C:/dir name/", true, true)?,
            r#"/select,"C:\dir name\\""#
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn explorer_rejects_unsafe_raw_arguments() {
        for target in [
            r#"C:/dir",/root,C:\other"#,
            "C:/a\0b",
            "//host/share",
            r"\\?\C:\file",
            "C:relative",
        ] {
            assert!(explorer_argument(target, true, false).is_err());
            assert!(explorer_argument(target, false, true).is_err());
        }
    }

    #[test]
    fn diagnostic_and_literal_targets() -> Result<(), GatewayError> {
        assert_eq!(position("a:1:3", None)?, ("a", Some((1, Some(3)))));
        assert_eq!(position("a:1", Some(&json!({})))?, ("a:1", None));
        assert!(position("a", Some(&json!({"line":0}))).is_err());
        assert_eq!(
            editor_args("idea", "a", false, Some("p"), Some((2, Some(1))))?.1,
            ["p", "--line", "2", "--column", "0", "a"]
        );
        assert_eq!(
            editor_args("cursor", "a & b", false, None, Some((2, None)))?.1,
            ["--classic", "--goto", "a & b:2"]
        );
        assert_eq!(
            editor_args("kiro", "a", true, None, None)?.1,
            ["ide", "--new-window", "a"]
        );
        Ok(())
    }
    #[test]
    fn rejects_shell_and_network_targets() {
        for target in [
            "--help",
            "javascript:test",
            "https://example.org",
            "//server/share",
            r"\\host\data",
        ] {
            assert!(local(target).is_err());
        }
        assert!(editor_args("cmd", "a", false, None, None).is_err());
    }
    #[test]
    fn expands_home_places_file_manager_last_and_checks_kiro_gui() -> Result<(), GatewayError> {
        let expanded = expand_home("~/workspace")?;
        assert!(Path::new(&expanded).is_absolute());
        assert!(expanded.ends_with("workspace"));
        if file_manager_available() {
            let list = available();
            assert_eq!(list.last().copied(), Some("file-manager"));
            assert!(reveal_in_file_manager_kind().is_some());
        }
        #[cfg(windows)]
        {
            assert!(is_direct_kiro_gui_exe(Path::new(r"C:\Tools\Kiro.exe")));
            assert!(!is_direct_kiro_gui_exe(Path::new(r"C:\Tools\kiro.cmd")));
        }
        Ok(())
    }
}
