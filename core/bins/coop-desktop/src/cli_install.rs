//! @layer L4
//! @purpose Desktop CLI launcher and user PATH ownership for the native Windows bundle.
//! @invariants Never replace a foreign launcher or remove an unowned PATH entry.

use coop_contracts::generated::ipc_channels::{
    CLI_COMMAND_ADD_TO_PATH_CHANNEL as ADD, CLI_COMMAND_GET_STATE_CHANNEL as STATE,
    CLI_COMMAND_INSTALL_CHANNEL as INSTALL, CLI_COMMAND_UNINSTALL_CHANNEL as UNINSTALL,
};
use serde_json::{Value, json};
#[cfg(windows)]
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

#[cfg(windows)]
mod registry;
#[cfg(all(test, windows))]
mod tests;

fn unavailable(channel: &str) -> Result<Value, String> {
    if channel == STATE {
        Ok(json!({"supported":false,"installedPath":null,"launcherPath":null,"onPath":false}))
    } else {
        Err("The coop-code command requires an installed Windows app with a bundled coop-server.exe.".into())
    }
}

pub fn dispatch(channel: &str, payload: &Value) -> Result<Value, String> {
    if !matches!(channel, STATE | INSTALL | UNINSTALL | ADD) || !payload.is_null() {
        return Err("Expected a CLI command channel with no arguments.".into());
    }
    #[cfg(not(windows))]
    return unavailable(channel);
    #[cfg(windows)]
    {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = LOCK.lock().map_err(|_| "CLI command state unavailable.")?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let dir = exe.parent().ok_or("Cannot locate the desktop bundle.")?;
        let mut server = dir.join("coop-server.exe");
        if !server.is_file() {
            server = dir.join("bin").join("coop-server.exe");
        }
        let mut args = std::env::args_os().skip(1);
        let mut home = None;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--home-dir") => home = args.next().map(PathBuf::from),
                Some("--server-bin") => return unavailable(channel),
                Some(
                    "--open" | "--app-id" | "--assets-dir" | "--webview-bin" | "--port"
                    | "--exit-after-ms",
                ) => {
                    args.next();
                }
                _ => {}
            }
        }
        let home = home.unwrap_or_else(crate::boot_paths::default_home_dir);
        run(channel, &home, &server, &mut registry::Registry)
    }
}

#[cfg(windows)]
#[derive(Clone, Debug, PartialEq)]
struct UserPath {
    raw: String,
    kind: u32,
}

#[cfg(windows)]
trait PathStore {
    fn read(&self) -> Result<UserPath, String>;
    fn replace(&mut self, before: &UserPath, raw: &str) -> Result<(), String>;
}

#[cfg(windows)]
fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.contains(['\r', '\n', '"', '\0']))
        .ok_or_else(|| format!("Cannot represent {} in a command file.", path.display()))
}

#[cfg(windows)]
fn launcher_script(home: &Path, launcher: &Path, server: &Path) -> Result<String, String> {
    let home = path_text(home)?.replace('%', "%%");
    let server = path_text(server)?.replace('%', "%%");
    let launcher = path_text(launcher)?.replace('%', "%%");
    let utf8 = !home.is_ascii() || !server.is_ascii();
    let mut lines = vec![
        "@echo off".to_string(),
        "rem Written by Co-op Code: runs the desktop app's bundled coop-code CLI.".into(),
        "setlocal EnableExtensions DisableDelayedExpansion".into(),
    ];
    if utf8 {
        lines.push(
            "for /f \"tokens=2 delims=:.\" %%c in ('chcp') do set \"coop_codepage=%%c\"".into(),
        );
        lines.push("chcp 65001 >nul".into());
    }
    lines.extend([
        format!("set \"COOP_CODE_CLI_PATH={launcher}\""),
        format!("if not defined COOP_CODE_HOME set \"COOP_CODE_HOME={home}\""),
        format!("if exist \"{server}\" goto run"),
        "echo Co-op Code has moved or been removed. Reinstall the CLI command. 1>&2".into(),
        "set \"coop_exit=127\"".into(),
        "goto finish".into(),
        ":run".into(),
        format!("\"{server}\" %*"),
        "set \"coop_exit=%ERRORLEVEL%\"".into(),
        ":finish".into(),
    ]);
    if utf8 {
        lines.push("if defined coop_codepage chcp %coop_codepage% >nul".into());
    }
    lines.push("exit /b %coop_exit%\r\n".into());
    Ok(lines.join("\r\n"))
}

#[cfg(windows)]
fn metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    use std::os::windows::fs::MetadataExt;
    match fs::symlink_metadata(path) {
        Ok(info) if info.file_attributes() & 0x400 != 0 => {
            Err(format!("Refusing a reparse point at {}.", path.display()))
        }
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot inspect {}: {e}", path.display())),
    }
}

#[cfg(windows)]
fn matches_file(path: &Path, expected: &str) -> Result<Option<bool>, String> {
    let Some(info) = metadata(path)? else {
        return Ok(None);
    };
    if !info.is_file() || info.len() != expected.len() as u64 {
        return Ok(Some(false));
    }
    fs::read(path)
        .map(|bytes| Some(bytes == expected.as_bytes()))
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn create(path: &Path, content: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("Missing CLI directory.")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    metadata(dir)?;
    let mut file =
        fs::File::create_new(path).map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
    if let Err(err) = file
        .write_all(content.as_bytes())
        .and_then(|_| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(format!("Cannot write {}: {err}", path.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn normalized_dir(entry: &str) -> String {
    entry
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_lowercase()
}

#[cfg(windows)]
fn run(
    channel: &str,
    home: &Path,
    server: &Path,
    store: &mut impl PathStore,
) -> Result<Value, String> {
    if channel == ADD {
        return Err("On Windows, use Install to add coop-code to your user PATH. Shell startup files are not supported.".into());
    }
    let supported = server.is_file();
    if !supported && channel != UNINSTALL {
        return unavailable(channel);
    }
    let bin = home.join("bin");
    let data = home.join("userdata");
    let launcher = bin.join("coop-code.cmd");
    let marker = data.join("cli-command-path-entry");
    let directory = path_text(&bin)?;
    if directory.contains(';') {
        return Err("Cannot add a directory containing ';' to PATH.".into());
    }
    metadata(home)?;
    metadata(&bin)?;
    metadata(&data)?;
    let script = launcher_script(home, &launcher, server)?;
    let existing = matches_file(&launcher, &script)?;
    let ownership = format!("{directory}\n");
    let owned = match matches_file(&marker, &ownership)? {
        Some(false) => {
            return Err(format!(
                "Unrecognized PATH ownership record at {}.",
                marker.display()
            ));
        }
        other => other.is_some(),
    };
    let mut ready = existing == Some(true);
    let mut installed = false;
    if channel == INSTALL || owned {
        let before = store.read()?;
        let entries: Vec<_> = before.raw.split(';').collect();
        let normalized = normalized_dir(directory);
        let mut matches = entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| (normalized_dir(entry) == normalized).then_some(index));
        let found = matches.next();
        installed = owned && found.is_some();
        if channel == INSTALL {
            if before.kind != 1 && directory.contains('%') {
                return Err("Cannot add a literal percent sign to an expandable PATH.".into());
            }
            for ext in ["exe", "com", "bat", "ps1"] {
                let other = bin.join(format!("coop-code.{ext}"));
                if metadata(&other)?.is_some() {
                    return Err(format!("Another command exists at {}.", other.display()));
                }
            }
            match existing {
                Some(false) => {
                    return Err(format!(
                        "Refusing to overwrite another launcher at {}.",
                        launcher.display()
                    ));
                }
                None => create(&launcher, &script)?,
                Some(true) => {}
            }
            ready = true;
            if found.is_none() {
                let next = if before.raw.is_empty() {
                    directory.to_owned()
                } else {
                    format!("{};{directory}", before.raw)
                };
                if !owned {
                    create(&marker, &ownership)?;
                }
                if let Err(error) = store.replace(&before, &next) {
                    if !owned && matches_file(&marker, &ownership)? == Some(true) {
                        fs::remove_file(&marker)
                            .map_err(|e| format!("{error} Cannot clear PATH ownership: {e}"))?;
                    }
                    return Err(error);
                }
                installed = true;
            }
        } else if channel == UNINSTALL {
            if let Some(index) = found {
                if entries[index] != directory || matches.next().is_some() {
                    return Err("The coop-code PATH entry was edited or duplicated. PATH was left unchanged.".into());
                }
                let mut kept = entries;
                kept.remove(index);
                store.replace(&before, &kept.join(";"))?;
            }
            fs::remove_file(&marker).map_err(|e| format!("Could not clear PATH ownership: {e}"))?;
            installed = false;
        }
    }
    if channel == UNINSTALL {
        let first = data.join("cli-command-first-launch");
        if metadata(&first)?.is_none() {
            create(&first, "")?;
        }
    }
    if !supported {
        return unavailable(STATE);
    }
    Ok(json!({"supported":true,
        "installedPath":(installed && ready).then_some(&launcher),
        "launcherPath":ready.then_some(&launcher),
        "onPath":installed && ready}))
}
