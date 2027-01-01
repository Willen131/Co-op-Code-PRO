//! WSL availability is independent of the distro count. A managed host cannot start a Linux server.
use super::*;

#[cfg(windows)]
#[path = "wsl_registry.rs"]
mod registry;

fn passive_inventory() -> Vec<crate::remote_push::WslDistroInfo> {
    #[cfg(windows)]
    {
        registry::installed()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn explicit_selection(channel: &str, payload: &Value) -> bool {
    channel == SET_WSL_DISTRO_CHANNEL && payload.as_str().is_some_and(valid_name)
}

#[cfg(windows)]
fn registry_policy_blocks_wsl() -> bool {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            root: isize,
            subkey: *const u16,
            options: u32,
            sam: u32,
            result: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            key: isize,
            value_name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            size: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }
    struct RegKeyGuard(isize);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: closes key handle acquired from RegOpenKeyExW.
                unsafe {
                    let _ = RegCloseKey(self.0);
                }
            }
        }
    }
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    const KEY_READ: u32 = 0x0002_0019;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PATH_NOT_FOUND: i32 = 3;
    const REG_DWORD: u32 = 4;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let subkey = wide(r"SOFTWARE\Policies\CoopCode\CoopCode");
    let mut handle = 0isize;
    // SAFETY: predefined HKLM root, NUL-terminated subkey, writable handle output.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            0,
            KEY_READ,
            &mut handle,
        )
    };
    match status {
        ERROR_SUCCESS => {
            let _guard = RegKeyGuard(handle);
            let name = wide("AllowWsl");
            let (mut kind, mut data, mut size) = (0u32, [0u8; 4], 4u32);
            // SAFETY: open key handle, NUL-terminated value name, 4-byte output buffer.
            let q = unsafe {
                RegQueryValueExW(
                    handle,
                    name.as_ptr(),
                    std::ptr::null_mut(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut size,
                )
            };
            !(q == ERROR_SUCCESS && kind == REG_DWORD && size == 4 && u32::from_le_bytes(data) == 1)
        }
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => false,
        _ => true,
    }
}

fn valid_name(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.trim() == s
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b' '))
}

fn available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(probe_installation)
}

fn probe_installation() -> bool {
    if !cfg!(windows)
        || Path::new(r"C:\Program Files\CoopCode\policy.json")
            .try_exists()
            .unwrap_or(true)
    {
        return false;
    }
    let Some(root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let system = PathBuf::from(root).join("System32");
    if !system.join("wsl.exe").is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        !registry_policy_blocks_wsl()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn preferences(home: Option<&Path>, channel: &str, p: &Value) -> Result<Value, IpcError> {
    static WRITE: Mutex<()> = Mutex::new(());
    let _lock = WRITE.lock();
    let fail = |reason: &str| IpcError::Host {
        channel: channel.into(),
        message: reason.into(),
    };
    let Some(home) = home else {
        if channel == GET_WSL_STATE_CHANNEL {
            return Ok(json!({"localEnvironmentEnabled":false}));
        }
        return Err(fail("Desktop storage unavailable."));
    };
    let file = home
        .join("userdata")
        .join(crate::legacy_home::DESKTOP_SETTINGS_FILE);
    let mut settings = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| fail("Invalid desktop settings."))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        _ => return Err(fail("Cannot read desktop settings.")),
    };
    let invalid = || IpcError::InvalidPayload {
        channel: channel.into(),
        reason: "Invalid WSL preference.".into(),
    };
    let enabled = settings["wslBackendEnabled"]
        .as_bool()
        .unwrap_or_else(|| settings["wslMode"] == "wsl");
    if settings["localEnvironmentEnabled"] != false
        && p == true
        && (channel == SET_WSL_BACKEND_ENABLED_CHANNEL
            || (channel == SET_WSL_ONLY_CHANNEL && enabled))
    {
        return Err(fail(
            "WSL hosting is unavailable in this build. The Windows backend remains active.",
        ));
    }
    match channel {
        GET_WSL_STATE_CHANNEL => return Ok(settings),
        SET_WSL_BACKEND_ENABLED_CHANNEL => {
            let enabled = p.as_bool().ok_or_else(invalid)?;
            settings["wslBackendEnabled"] = json!(enabled);
            if let Some(obj) = settings.as_object_mut() {
                obj.remove("wslMode");
            }
            if !enabled {
                settings["wslOnly"] = json!(false);
            }
        }
        SET_WSL_DISTRO_CHANNEL if p.is_null() || p.is_string() => {
            settings["wslDistro"] = json!(p.as_str().filter(|s| valid_name(s)));
        }
        SET_WSL_ONLY_CHANNEL => settings["wslOnly"] = json!(p.as_bool().ok_or_else(invalid)?),
        _ => return Err(invalid()),
    }
    write_client_settings_atomic(&file, &settings).map_err(|e| fail(&e))?;
    Ok(settings)
}

impl LiveDesktopHostPort {
    pub(super) fn wsl_ipc(&self, channel: &str, payload: &Value) -> Result<Value, IpcError> {
        let prefs = preferences(self.home_dir(), channel, payload)?;
        let available = prefs["localEnvironmentEnabled"] != false && available();
        let enabled = prefs["wslBackendEnabled"]
            .as_bool()
            .unwrap_or_else(|| prefs["wslMode"] == "wsl");
        let only = prefs["wslOnly"] == true;
        let distro = prefs["wslDistro"].as_str().filter(|s| valid_name(s));
        let distros = if !available {
            Vec::new()
        } else if !explicit_selection(channel, payload) {
            passive_inventory()
        } else {
            let controller = self.remote_push.clone();
            std::thread::Builder::new()
                .name("coop-wsl-list".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()?;
                    rt.block_on(controller.list_wsl_distros()).ok()
                })
                .ok()
                .and_then(|t| t.join().ok())
                .flatten()
                .unwrap_or_else(passive_inventory)
        };
        let error = if enabled && !only && available {
            if distros.is_empty() {
                Some("No WSL distribution is available.")
            } else if distro.is_some_and(|name| !distros.iter().any(|d| d.name == name)) {
                Some("The selected WSL distribution is unavailable.")
            } else {
                Some("WSL backend is not running.")
            }
        } else {
            None
        };
        Ok(
            json!({"enabled":enabled,"distro":distro,"available":available,"wslOnly":only,
            "distros":distros.into_iter().map(|d|json!({"name":d.name,"version":d.version,"isDefault":d.is_default})).collect::<Vec<_>>(),
            "preflightError":error}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_state_and_disable_do_not_launch_wsl() {
        assert!(!explicit_selection(GET_WSL_STATE_CHANNEL, &Value::Null));
        assert!(!explicit_selection(GET_WSL_STATE_CHANNEL, &json!("Ubuntu")));
        assert!(!explicit_selection(
            SET_WSL_BACKEND_ENABLED_CHANNEL,
            &json!(false)
        ));
        assert!(!explicit_selection(SET_WSL_DISTRO_CHANNEL, &Value::Null));
        assert!(explicit_selection(
            SET_WSL_DISTRO_CHANNEL,
            &json!("Test VM")
        ));
    }
}
