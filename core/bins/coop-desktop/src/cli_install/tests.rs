use super::*;
use std::{fs, path::PathBuf};

struct MemoryPath {
    value: UserPath,
    fail_read: bool,
    fail_write: bool,
    writes: usize,
}

impl PathStore for MemoryPath {
    fn read(&self) -> Result<UserPath, String> {
        if self.fail_read {
            Err("cannot read".into())
        } else {
            Ok(self.value.clone())
        }
    }

    fn replace(&mut self, before: &UserPath, raw: &str) -> Result<(), String> {
        assert_eq!(before, &self.value);
        if self.fail_write {
            return Err("concurrent change".into());
        }
        self.value.raw = raw.to_owned();
        self.writes += 1;
        Ok(())
    }
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    server: PathBuf,
    path: MemoryPath,
}

impl Fixture {
    fn new() -> std::io::Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .ok_or_else(|| std::io::Error::other("Workspace missing"))?
            .join(".tmp")
            .join(format!(
                "coop-cli-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
        fs::create_dir_all(&root)?;
        let home = root.join("中文 & local");
        fs::create_dir_all(home.join("userdata"))?;
        let server = root.join("app (100%!)").join("coop-server.exe");
        fs::create_dir(root.join("app (100%!)"))?;
        fs::write(&server, b"test fixture, never execute")?;
        Ok(Self {
            root,
            home,
            server,
            path: MemoryPath {
                value: UserPath {
                    raw: r";%USERPROFILE%\工具;;C:\Tools;".to_owned(),
                    kind: 2,
                },
                fail_read: false,
                fail_write: false,
                writes: 0,
            },
        })
    }

    fn call(&mut self, channel: &str) -> Result<Value, String> {
        run(channel, &self.home, &self.server, &mut self.path)
    }

    fn marker(&self) -> PathBuf {
        self.home.join("userdata/cli-command-path-entry")
    }
    fn launcher(&self) -> PathBuf {
        self.home.join("bin").join("coop-code.cmd")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn installs_once_and_removes_only_our_entry_keeping_the_launcher() -> TestResult {
    let mut f = Fixture::new()?;
    let original = f.path.value.raw.clone();
    let bin = f.home.join("bin");
    assert!(f.call(ADD).is_err());
    let state = f.call(INSTALL)?;
    assert_eq!(
        state,
        json!({"supported":true,"onPath":true,"installedPath":f.launcher(),"launcherPath":f.launcher()})
    );
    assert_eq!(f.call(STATE)?, state);
    assert_eq!(f.call(INSTALL)?, state);
    assert!(f.call(ADD).is_err());
    assert_eq!(f.path.writes, 1);
    assert_eq!(f.path.value.raw, format!("{original};{}", bin.display()));
    let script = fs::read_to_string(f.launcher())?;
    assert!(script.contains("app (100%%!)"));
    assert!(script.contains("coop-server.exe\" %*"));
    assert!(script.contains("DisableDelayedExpansion"));
    assert!(script.contains("chcp 65001"));
    f.path.value.raw.push_str(r";E:\Added;;");
    let removed = f.call(UNINSTALL)?;
    assert_eq!(
        removed,
        json!({"supported":true,"onPath":false,"installedPath":null,"launcherPath":f.launcher()})
    );
    assert_eq!(f.path.value.raw, format!(r"{original};E:\Added;;"));
    assert!(!f.marker().exists());
    assert_eq!(f.call(UNINSTALL)?, removed);
    assert_eq!(f.path.writes, 2);
    Ok(())
}

#[test]
fn never_claims_a_preexisting_entry_or_removes_a_foreign_marker() -> TestResult {
    let mut f = Fixture::new()?;
    f.path.value.raw = format!("{}\\;", f.home.join("BIN").display());
    assert!(f.call(INSTALL)?["installedPath"].is_null());
    assert!(f.launcher().exists());
    assert!(!f.marker().exists());
    f.call(UNINSTALL)?;
    fs::write(f.marker(), b"other home")?;
    assert!(f.call(UNINSTALL).is_err());
    assert_eq!(fs::read(f.marker())?, b"other home");
    assert_eq!(f.path.writes, 0);
    Ok(())
}

#[test]
fn read_write_and_validation_errors_never_leave_owned_entries() -> TestResult {
    let mut f = Fixture::new()?;
    f.path.fail_read = true;
    assert!(f.call(INSTALL).is_err());
    f.path.fail_read = false;
    f.path.fail_write = true;
    assert!(f.call(INSTALL).is_err());
    assert!(!f.marker().exists());
    f.path.fail_write = false;
    f.home = f.root.join("split;folder");
    assert!(f.call(INSTALL).is_err());
    assert_eq!(f.path.writes, 0);
    Ok(())
}

#[test]
fn rejects_foreign_files_and_missing_bundles() -> TestResult {
    let mut f = Fixture::new()?;
    fs::create_dir(f.home.join("bin"))?;
    fs::write(f.launcher(), b"user wrapper")?;
    assert!(f.call(INSTALL).is_err());
    assert_eq!(fs::read(f.launcher())?, b"user wrapper");
    assert!(f.call(STATE)?["launcherPath"].is_null());
    fs::remove_file(&f.server)?;
    assert_eq!(f.call(STATE)?["supported"], false);
    assert!(f.call(INSTALL).is_err());
    assert_eq!(f.path.writes, 0);
    Ok(())
}

#[test]
fn handles_forward_slashes_in_the_explicit_home_and_refuses_ambiguous_removal() -> TestResult {
    let mut f = Fixture::new()?;
    f.home = PathBuf::from(f.home.to_string_lossy().replace('\\', "/"));
    f.path.value.raw.clear();
    f.path.value.kind = 1;
    let installed = f.call(INSTALL)?;
    assert_eq!(f.call(STATE)?, installed);
    f.path.value.raw = format!("{0};{0}", f.path.value.raw);
    let duplicated = f.path.value.clone();
    assert!(f.call(UNINSTALL).is_err());
    assert_eq!(f.path.value, duplicated);
    assert!(f.marker().exists());
    assert_eq!(f.path.writes, 1);
    Ok(())
}

#[test]
fn rejects_invalid_ipc_before_accessing_host_state() {
    assert!(dispatch(INSTALL, &json!({"homeDir":"untrusted"})).is_err());
    assert!(dispatch("unknown", &Value::Null).is_err());
}

#[test]
fn a_new_windows_shell_resolves_the_launcher_only_while_installed() -> TestResult {
    use std::os::windows::process::CommandExt;
    let mut f = Fixture::new()?;
    // The test runner's --list is a side-effect-free way to prove argument forwarding.
    fs::copy(std::env::current_exe()?, &f.server)?;
    let system = PathBuf::from(std::env::var_os("SystemRoot").ok_or("Missing Windows folder")?)
        .join("System32");
    f.path.value.raw = system.to_str().ok_or("Invalid System32 path")?.to_owned();
    let shell = |f: &Fixture| {
        std::process::Command::new(system.join("cmd.exe"))
            .args(["/d", "/c", "coop-code --list cli_install::"])
            .current_dir(&f.root)
            .env_clear()
            .env("SystemRoot", system.parent().unwrap_or(&system))
            .env("ComSpec", system.join("cmd.exe"))
            .env("TEMP", &f.root)
            .env("TMP", &f.root)
            .env("USERPROFILE", &f.home)
            .env("PATH", &f.path.value.raw)
            .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
            .creation_flags(0x08000000)
            .output()
    };
    assert_eq!(f.call(STATE)?["onPath"], false);
    assert!(!shell(&f)?.status.success());
    let installed = f.call(INSTALL)?;
    assert_eq!(f.call(STATE)?, installed);
    assert_eq!(
        fs::read_to_string(f.marker())?,
        format!("{}\n", f.home.join("bin").display())
    );
    let run = shell(&f)?;
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("cli_install::tests::"));
    assert!(f.call(ADD).is_err());
    f.call(UNINSTALL)?;
    assert_eq!(f.call(STATE)?["onPath"], false);
    assert!(!shell(&f)?.status.success());
    assert_eq!(f.path.value.raw, system.to_string_lossy());
    assert!(f.launcher().is_file());
    assert!(f.home.join("userdata/cli-command-first-launch").is_file());
    assert!(!f.marker().exists());
    Ok(())
}
