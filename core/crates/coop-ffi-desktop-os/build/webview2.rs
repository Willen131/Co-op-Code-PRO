//! Acquire and verify the pinned WebView2 SDK without shelling out to PowerShell.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, io};

use super::run;

const VERSION: &str = "1.0.2903.40";
const SHA256: &str = "ef128016dd1e51c59178c827ed5b8aa3322c57afa8675d930f8109505542ad74";
const FILES: [&str; 4] = [
    "build/native/include/WebView2.h",
    "build/native/x86/WebView2LoaderStatic.lib",
    "build/native/x64/WebView2LoaderStatic.lib",
    "build/native/arm64/WebView2LoaderStatic.lib",
];

pub(super) fn prepare(cache: &Path, out: &Path) -> io::Result<()> {
    println!("cargo:rerun-if-env-changed=COOP_WEBVIEW2_SDK_PACKAGE");
    println!("cargo:rerun-if-env-changed=CARGO_NET_OFFLINE");
    let (package, download) = match env::var_os("COOP_WEBVIEW2_SDK_PACKAGE") {
        Some(path) => (PathBuf::from(path), false),
        None => (
            cache.join(format!("Microsoft.Web.WebView2.{VERSION}.nupkg")),
            !matches!(env::var("CARGO_NET_OFFLINE").as_deref(), Ok("true" | "1")),
        ),
    };
    println!("cargo:rerun-if-changed={}", package.display());
    ensure_package(&package, download)?;
    if cfg!(windows) {
        run(Command::new("tar.exe")
            .arg("-xf")
            .arg(package)
            .arg("-C")
            .arg(out)
            .args(FILES))
    } else {
        run(Command::new("unzip")
            .arg("-oq")
            .arg(package)
            .args(FILES)
            .arg("-d")
            .arg(out))
    }
}

pub(super) fn ensure_package(package: &Path, download: bool) -> io::Result<()> {
    if package.try_exists()? {
        return verify(package);
    }
    if !download {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "offline WebView2 {VERSION} package missing at {}",
                package.display()
            ),
        ));
    }
    let url = format!(
        "https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/{VERSION}/microsoft.web.webview2.{VERSION}.nupkg"
    );
    fs::create_dir_all(package.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    // Publish only complete, verified packages, even for concurrent builds.
    let temp = package.with_extension(format!("{}.download", std::process::id()));
    let result = run(
        Command::new(if cfg!(windows) { "curl.exe" } else { "curl" })
            .args([
                "--disable",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-time",
                "120",
            ])
            .arg(url)
            .arg("--output")
            .arg(&temp),
    )
    .and_then(|()| verify(&temp))
    .and_then(|()| fs::rename(&temp, package));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn verify(path: &Path) -> io::Result<()> {
    if sha256(path)? != SHA256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("WebView2 {VERSION} SHA-256 mismatch at {}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn sha256(path: &Path) -> io::Result<String> {
    use std::ffi::c_void;
    use std::ptr;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptHash(
            algorithm: *mut c_void,
            secret: *const u8,
            secret_len: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
        ) -> i32;
    }
    const BCRYPT_SHA256_ALG_HANDLE: *mut c_void = 0x41 as *mut c_void;
    let bytes = fs::read(path)?;
    let len = u32::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidData)?;
    let mut digest = [0u8; 32];
    // SAFETY: the Windows SHA-256 pseudo-handle needs no key. Both buffers outlive the call.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            ptr::null(),
            0,
            bytes.as_ptr(),
            len,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!("BCryptHash failed: {status:#x}")));
    }
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(not(windows))]
fn sha256(path: &Path) -> io::Result<String> {
    let mut hash = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("shasum");
        cmd.args(["-a", "256"]);
        cmd
    } else {
        Command::new("sha256sum")
    };
    let output = hash.stdin(fs::File::open(path)?).output()?;
    if !output.status.success() {
        return Err(io::Error::other("WebView2 SHA-256 calculation failed"));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned())
}
