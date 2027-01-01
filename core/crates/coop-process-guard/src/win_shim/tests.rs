use super::*;
use crate::{GuardedChild, ProcessGuardError, SpawnSpec};
use std::{fs, io, time::Duration};
use tokio::io::AsyncReadExt;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Directory(PathBuf);

impl Directory {
    fn new(name: &str) -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!("coop shim {name} {}", std::process::id()));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }

    fn spec(&self, path: &Path, args: &[&str]) -> SpawnSpec {
        SpawnSpec {
            program: path.to_owned(),
            args: args.iter().map(OsString::from).collect(),
            cwd: Some(self.0.clone()),
            env_clear: true,
            envs: ["PATH", "SystemRoot", "TEMP", "TMP", "USERPROFILE"]
                .into_iter()
                .filter_map(|key| std::env::var_os(key).map(|v| (key.into(), v)))
                .collect(),
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        }
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn run(spec: SpawnSpec) -> TestResult<String> {
    let mut child = GuardedChild::spawn(spec)?;
    let mut out = String::new();
    let mut err = String::new();
    let mut stdout = child.take_stdout().ok_or("stdout")?;
    let mut stderr = child.take_stderr().ok_or("stderr")?;
    let (status, a, b) = tokio::join!(
        child.wait(),
        stdout.read_to_string(&mut out),
        stderr.read_to_string(&mut err)
    );
    a?;
    b?;
    assert!(status?.success(), "{err}");
    Ok(out)
}

const NPM: &str = r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0
IF EXIST "%dp0%\node.exe" (
  SET "_prog=%dp0%\node.exe"
) ELSE (
  SET "_prog=node"
  SET PATHEXT=%PATHEXT:;.JS;=;%
)
endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\main.cjs" %*
"#;
const PNPM: &str = r#"@SETLOCAL
@IF NOT DEFINED NODE_PATH (
  @SET "NODE_PATH=C:\local modules"
) ELSE (
  @SET "NODE_PATH=C:\local modules;%NODE_PATH%"
)
@IF EXIST "%~dp0\node.exe" (
  "%~dp0\node.exe"  "%~dp0\main.cjs" %*
) ELSE (
  @SET PATHEXT=%PATHEXT:;.JS;=;%
  node  "%~dp0\main.cjs" %*
)
"#;

#[tokio::test]
async fn npm_pnpm_and_yarn_pass_json_and_multiline_arguments_to_node() -> TestResult {
    let dir = Directory::new("node")?;
    fs::write(
        dir.0.join("main.cjs"),
        "process.stdout.write(JSON.stringify([process.argv.slice(2),process.env.NODE_PATH]))",
    )?;
    let args = [
        "",
        "spaces \\",
        "first\r\nsecond",
        "%PATH% !X! & | ^",
        r#"{"msg":"text"}"#,
        "代码",
    ];
    for (name, body, modules) in [
        ("npm.cmd", NPM, "old"),
        ("pnpm.cmd", PNPM, r"C:\local modules;old"),
        (
            "yarn.cmd",
            r#"@IF EXIST "%~dp0\node.exe" (
  "%~dp0\node.exe" "%~dp0\main.cjs" %*
) ELSE (
  @SETLOCAL
  @SET PATHEXT=%PATHEXT:;.JS;=;%
  node "%~dp0\main.cjs" %*
)"#,
            "old",
        ),
    ] {
        let path = dir.0.join(name);
        fs::write(&path, body.replace('\n', "\r\n"))?;
        let mut spec = dir.spec(&path, &args);
        spec.envs.push(("NODE_PATH".into(), "old".into()));
        let result: serde_json::Value = serde_json::from_str(&run(spec).await?)?;
        assert_eq!(result, serde_json::json!([args, modules]));
    }
    Ok(())
}

#[tokio::test]
async fn batch_paths_use_literal_cmd_arguments_or_fail_before_launch() -> TestResult {
    let dir = Directory::new("fallback")?;
    for ext in ["BaT", "CmD"] {
        let file = format!("with spaces.{ext}");
        fs::write(dir.0.join(&file), "@echo off\r\necho(%1\r\n")?;
        let path = dir.0.join(format!("{file}. . "));
        let arg = "a & b | c ^ !PATH! < > (x)";
        assert_eq!(
            run(dir.spec(&path, &[arg])).await?.trim(),
            format!("\"{arg}\"")
        );
        for invalid in [
            "%PATH%",
            "quote\"",
            "line\nbreak",
            "carriage\rreturn",
            "nul\0",
        ] {
            let result = GuardedChild::spawn(dir.spec(&path, &[invalid]));
            assert!(
                matches!(result,Err(ProcessGuardError::Io(err)) if err.kind()==io::ErrorKind::InvalidInput)
            );
        }
    }
    Ok(())
}

#[test]
fn template_cache_expires_on_size_or_modification_time() -> TestResult {
    let dir = Directory::new("cache")?;
    let file = dir.0.join("cli.cmd");
    let initial = "node \"%~dp0\\x.js\" %*";
    fs::write(&file, initial)?;
    let stamp = fs::metadata(&file)?.modified()?;
    assert_eq!(cached(&file).ok_or("script")?.target, Path::new("x.js"));
    fs::write(&file, initial.replace("x.js", "y.js"))?;
    File::options()
        .write(true)
        .open(&file)?
        .set_modified(stamp + Duration::from_secs(10))?;
    assert_eq!(cached(&file).ok_or("new script")?.target, Path::new("y.js"));
    let stamp = fs::metadata(&file)?.modified()?;
    fs::write(&file, format!("{initial}\necho extra"))?;
    File::options()
        .write(true)
        .open(&file)?
        .set_modified(stamp)?;
    assert!(cached(&file).is_none());
    Ok(())
}

#[test]
fn only_known_forwarding_templates_are_eligible() {
    let exe = format!(
        "{}\r\n{}",
        NPM_HEADER.join("\r\n"),
        r#""%dp0%\bin\cli.exe" %*"#
    );
    assert!(parse(&exe).is_some_and(|t| !t.node && t.target == Path::new(r"bin\cli.exe")));
    for body in [
        format!("echo changed\n{NPM}"),
        NPM.replace("SET dp0=%~dp0", "SET dp0=%~dp0 "),
        NPM.replace("main.cjs", "%OTHER%\\file.js"),
        NPM.replace("main.cjs", "C:\\file.js"),
        NPM.replace("main.cjs", "..\\..\\file.js"),
        PNPM.replacen("main.cjs", "different.cjs", 1),
        PNPM.replace(" %*", " %* & echo changed"),
    ] {
        assert!(parse(&body).is_none());
    }
}
