//! @layer L4
//! @purpose Embed desktop resources in the Windows executable.
//! @invariants Resource inputs stay relative to the resources directory.
//! @public-surface Cargo build script

use std::{env, io, path::PathBuf, process::Command};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    println!("cargo:rerun-if-changed=resources");
    println!("cargo:rerun-if-env-changed=RC");
    let msvc = env::var("CARGO_CFG_TARGET_ENV")? == "msvc";
    let out = PathBuf::from(env::var("OUT_DIR")?).join(if msvc { "app.res" } else { "app.o" });
    let mut rc = Command::new(env::var_os("RC").unwrap_or_else(|| {
        if msvc {
            "rc.exe".into()
        } else {
            "windres".into()
        }
    }));
    rc.current_dir("resources");
    if msvc {
        rc.args(["/nologo", "/fo"]).arg(&out).arg("coop-desktop.rc");
        println!("cargo:rustc-link-arg-bin=coop-desktop=/MANIFEST:NO");
    } else {
        rc.args(["-O", "coff", "-i", "coop-desktop.rc", "-o"])
            .arg(&out);
        println!("cargo:rustc-link-arg-bin=coop-desktop=-static");
    }
    if !rc.status()?.success() {
        return Err(io::Error::other(format!("{rc:?} failed")).into());
    }
    println!("cargo:rustc-link-arg-bin=coop-desktop={}", out.display());
    Ok(())
}
