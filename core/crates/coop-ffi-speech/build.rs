use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command) -> Result<(), Box<dyn std::error::Error>> {
    if !command.status()?.success() {
        return Err(format!("native build failed: {command:?}").into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let src = "../../../native-cpp/speech-engine";
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let target = env::var("TARGET")?;
    // Keep tensor kernels optimized even in debug test binaries.
    let config = "Release";
    println!("cargo:rerun-if-changed={src}");
    let mut configure = Command::new("cmake");
    configure
        .args(["-S", src, "-B"])
        .arg(&out)
        .arg("-DBUILD_TESTING=OFF")
        .arg(format!("-DCMAKE_BUILD_TYPE={config}"))
        .arg(format!(
            "-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY={}",
            out.display()
        ));
    if target.ends_with("windows-gnu") {
        configure.args(["-G", "Ninja"]);
    }
    run(&mut configure)?;
    let mut build = Command::new("cmake");
    build
        .arg("--build")
        .arg(&out)
        .args(["--config", config, "--parallel", &env::var("NUM_JOBS")?]);
    if target.ends_with("windows-msvc") {
        // MSVC appends _CL_ after CMake's flags, preserving the generator's defaults.
        let mut flags = env::var_os("_CL_").unwrap_or_default();
        flags.push(" /GR-");
        build.env("_CL_", flags);
    }
    run(&mut build)?;
    for p in [&out, &out.join(config)] {
        println!("cargo:rustc-link-search=native={}", p.display());
    }
    for name in [
        "coop_speech_engine",
        "whisper",
        "ggml",
        "ggml-cpu",
        "ggml-base",
    ] {
        println!("cargo:rustc-link-lib=static={name}");
    }
    if target.contains("apple") {
        println!("cargo:rustc-link-lib=c++");
    } else if target.ends_with("windows-gnu") {
        let cxx = env::var("CXX").unwrap_or_else(|_| "g++".to_owned());
        for lib in ["stdc++", "winpthread"] {
            let result = Command::new(&cxx)
                .arg(format!("-print-file-name=lib{lib}.a"))
                .output()?;
            let path = PathBuf::from(String::from_utf8(result.stdout)?.trim());
            let directory = path.parent().ok_or("missing static C++ library")?;
            println!("cargo:rustc-link-search=native={}", directory.display());
            println!("cargo:rustc-link-lib=static={lib}");
        }
    } else if !target.contains("msvc") {
        println!("cargo:rustc-link-lib=stdc++");
        if target.contains("linux") {
            println!("cargo:rustc-link-lib=dl");
        }
    }
    Ok(())
}
