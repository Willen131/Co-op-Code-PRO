//! Link the native desktop OS library and locate the WebView2 SDK.
use std::{env, io, path::PathBuf, process::Command};

#[path = "build/webview2.rs"]
mod webview2;

#[cfg(test)]
#[path = "build/webview2_tests.rs"]
mod webview2_tests;

fn run(command: &mut Command) -> io::Result<()> {
    if command.status()?.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("failed to run {command:?}")))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let src = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("../../../native-cpp/os-capture");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let msvc = env::var("CARGO_CFG_TARGET_ENV")? == "msvc";
    let os = env::var("CARGO_CFG_TARGET_OS")?;
    let cxx = match env::var_os("CXX") {
        Some(name) => name,
        None if msvc => "cl".into(),
        None => "g++".into(),
    };
    println!("cargo:rerun-if-env-changed=CXX");
    println!("cargo:rerun-if-env-changed=AR");
    println!("cargo:rerun-if-changed={}", src.join("src").display());
    println!("cargo:rerun-if-changed={}", src.join("include").display());

    let mut objects = Vec::new();
    let mut sources = vec![
        "capture_api",
        "win32_titlebar",
        "win32_uia_dxgi",
        "linux_capture",
        "webauthn",
    ];
    if os == "windows" {
        webview2::prepare(&src.join("../../.cache/webview2-sdk"), &out)?;
        sources.push("webview2");
        sources.push("migration_window");
        if msvc {
            let platform = match env::var("CARGO_CFG_TARGET_ARCH")?.as_str() {
                "aarch64" => "arm64",
                "x86" => "x86",
                _ => "x64",
            };
            let lib = out.join("build/native").join(platform);
            println!("cargo:rustc-link-search=native={}", lib.display());
        }
    }
    for name in sources {
        let mut compiler = Command::new(&cxx);
        compiler.current_dir(&out);
        if name == "webview2" {
            if msvc {
                compiler.arg("/Ibuild/native/include");
            } else {
                compiler.args(["-isystem", "build/native/include"]);
            }
        }
        let object = if msvc {
            compiler.args([
                "/nologo",
                "/std:c++20",
                "/EHsc",
                "/GR-",
                "/utf-8",
                "/W4",
                "/WX",
                "/c",
                "/I",
            ]);
            format!("{name}.obj")
        } else {
            compiler.args([
                "-std=c++20",
                "-Wall",
                "-Wextra",
                "-Wpedantic",
                "-Werror",
                "-fno-rtti",
                "-fPIC",
                "-c",
                "-I",
            ]);
            format!("{name}.o")
        };
        compiler
            .arg(src.join("include"))
            .arg(src.join(format!("src/{name}.cpp")));
        if env::var("PROFILE")? == "release" {
            compiler.arg(if msvc { "/O2" } else { "-O2" });
        }
        run(&mut compiler)?;
        objects.push(object);
    }
    if msvc {
        run(Command::new("lib")
            .current_dir(&out)
            .args(["/nologo", "/OUT:coop_os_capture.lib"])
            .args(objects))?;
    } else {
        let ar = match env::var_os("AR") {
            Some(name) => name,
            None => "ar".into(),
        };
        run(Command::new(ar)
            .current_dir(&out)
            .args(["rcs", "libcoop_os_capture.a"])
            .args(objects))?;
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=coop_os_capture");
    if os == "windows" && msvc {
        println!("cargo:rustc-link-lib=static=WebView2LoaderStatic");
        println!("cargo:rustc-link-lib=version");
    } else if os == "windows" {
        for lib in ["stdc++", "winpthread"] {
            let result = Command::new(&cxx)
                .arg(format!("-print-file-name=lib{lib}.a"))
                .output()?;
            let path = PathBuf::from(String::from_utf8(result.stdout)?.trim());
            let directory = path.parent().ok_or("missing static C++ library")?;
            println!("cargo:rustc-link-search=native={}", directory.display());
            println!("cargo:rustc-link-lib=static={lib}");
        }
    } else if !msvc {
        let runtime = if os == "macos" { "c++" } else { "stdc++" };
        println!("cargo:rustc-link-lib={runtime}");
    }
    if os == "windows" {
        for lib in [
            "dwmapi",
            "comctl32",
            "gdi32",
            "user32",
            "shell32",
            "ole32",
            "oleaut32",
            "uiautomationcore",
            "windowscodecs",
            "uuid",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
    Ok(())
}
