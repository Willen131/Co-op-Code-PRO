//! Deterministic coop-server Linux musl .tar.zst release packager.
use crate::{
    Error, Result, root,
    tar_zst::{TarEntry, write_tar_zst},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn readme_text() -> String {
    format!(
        "Co-op Code Native Server {VERSION} (linux-x86_64-musl)\n\
=========================================================\n\
\n\
Contents:\n\
  bin/coop-server                       Static musl server binary (0755)\n\
  share/systemd/user/coop-server.service  systemd user service unit (0644)\n\
  LICENSE                               Project license (0644)\n\
  THIRD-PARTY-NOTICES.txt               Third-party notices (0644)\n\
  third-party-licenses/native.txt       Native dependency licenses (0644)\n\
  README.txt                            This guide (0644)\n\
\n\
Quick start (per-user systemd):\n\
  install -Dm755 bin/coop-server \"$HOME/.local/bin/coop-server\"\n\
  install -Dm644 share/systemd/user/coop-server.service \\\n\
    \"$HOME/.config/systemd/user/coop-server.service\"\n\
  systemctl --user daemon-reload\n\
  systemctl --user enable --now coop-server.service\n"
    )
}

pub(super) fn build_linux_tar_zst(
    binary_path: &Path,
    output_path: &Path,
    service_path: &Path,
    level: i32,
) -> Result<Value> {
    if !binary_path.is_file() {
        return Err(Error::Check(format!(
            "Linux coop-server binary not found: {}",
            binary_path.display()
        )));
    }
    if !service_path.is_file() {
        return Err(Error::Check(format!(
            "systemd service file not found: {}",
            service_path.display()
        )));
    }
    let mut entries = vec![
        TarEntry {
            arcname: "README.txt".into(),
            data: readme_text().into_bytes(),
            mode: 0o644,
        },
        TarEntry {
            arcname: "bin/coop-server".into(),
            data: fs::read(binary_path)?,
            mode: 0o755,
        },
        TarEntry {
            arcname: "share/systemd/user/coop-server.service".into(),
            data: fs::read(service_path)?,
            mode: 0o644,
        },
    ];
    for name in ["LICENSE", "THIRD-PARTY-NOTICES.txt", "third-party-licenses/native.txt"] {
        entries.push(TarEntry {
            arcname: name.into(),
            data: fs::read(root().join(name))?,
            mode: 0o644,
        });
    }
    entries.sort_by(|a, b| a.arcname.cmp(&b.arcname));
    let (sha256, size_bytes) = write_tar_zst(&entries, output_path, level)?;
    let entry_meta: Vec<Value> = entries
        .iter()
        .map(|e| {
            json!({
                "name": e.arcname,
                "mode": format!("0o{:o}", e.mode),
                "size_bytes": e.data.len(),
            })
        })
        .collect();
    Ok(json!({
        "archive": output_path.to_string_lossy(),
        "size_bytes": size_bytes,
        "sha256": sha256,
        "entries": entry_meta,
    }))
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let mut binary: Option<PathBuf> = None;
    let mut output = PathBuf::from(format!("dist/release-v{VERSION}"))
        .join(format!("coop-server-{VERSION}-linux-x86_64-musl.tar.zst"));
    let mut service = root().join("packaging/linux/coop-server.service");
    let mut level: i32 = 10;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) => (f, Some(v)),
            None => (arg.as_str(), None),
        };
        let next_val = |idx: &mut usize| -> Result<String> {
            if let Some(v) = inline {
                return Ok(v.to_owned());
            }
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| Error::Check(format!("missing value for {flag}")))
        };
        match flag {
            "--binary" => binary = Some(PathBuf::from(next_val(&mut i)?)),
            "--output" => output = PathBuf::from(next_val(&mut i)?),
            "--service" => service = PathBuf::from(next_val(&mut i)?),
            "--level" => {
                let raw = next_val(&mut i)?;
                level = raw
                    .parse::<i32>()
                    .map_err(|e| Error::Check(format!("invalid --level {raw:?}: {e}")))?;
            }
            "--help" | "-h" => {
                println!(
                    "usage: cargo xtask release linux --binary <path> [--output <path>] [--service <path>] [--level <n>]"
                );
                return Ok(());
            }
            other => return Err(Error::Check(format!("unknown release linux flag: {other}"))),
        }
        i += 1;
    }
    let binary = binary.ok_or_else(|| Error::Check("missing required flag: --binary".into()))?;
    let meta = build_linux_tar_zst(&binary, &output, &service, level)?;
    println!("{}", serde_json::to_string_pretty(&meta)?);
    Ok(())
}
