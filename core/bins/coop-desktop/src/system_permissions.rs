//! The desktop permission contract currently exposes only macOS Full Disk Access.
use serde_json::Value;

pub(super) fn check(payload: &Value, open: bool) -> Result<Value, String> {
    if payload.as_str() != Some("full-disk-access") {
        return Err("Unknown system settings pane.".into());
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = open;
        Ok(Value::Bool(false))
    }
    #[cfg(target_os = "macos")]
    {
        if open {
            let status = std::process::Command::new("/usr/bin/open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
                .status()
                .map_err(|_| "Unable to open Full Disk Access settings.")?;
            return Ok(Value::Bool(status.success()));
        }
        let home = std::env::home_dir().ok_or("Cannot locate the user profile.")?;
        let accessible = [
            "Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies",
            "Library/Cookies/Cookies.binarycookies",
        ]
        .iter()
        .any(|file| std::fs::File::open(home.join(file)).is_ok());
        Ok(Value::Bool(accessible))
    }
}
