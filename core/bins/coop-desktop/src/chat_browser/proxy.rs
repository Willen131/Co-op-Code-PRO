use reqwest::Url;
#[cfg(any(windows, test))]
use std::{
    net::{SocketAddr, TcpStream},
    time::Duration,
};

pub(super) fn local(address: &str) -> Option<u16> {
    let (host, port) = address.rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]")
        || port.starts_with('0')
        || port.len() > 5
        || !port.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    port.parse().ok()
}

fn rule<'a>(rules: &'a str, scheme: &str) -> Option<&'a str> {
    rules
        .split(';')
        .filter_map(|r| r.trim().split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case(scheme))
        .map(|(_, v)| v.trim())
}

fn http_prefix(input: &str) -> &str {
    if input
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
    {
        &input[7..]
    } else {
        input
    }
}

#[cfg(any(windows, test))]
pub(super) fn detect(raw: &str) -> Option<String> {
    let address = http_prefix(
        rule(raw, "https")
            .or_else(|| rule(raw, "http"))
            .unwrap_or(raw.trim()),
    );
    let port = local(address)?;
    let candidates: &[_] = match address.rsplit_once(':')?.0 {
        "localhost" => &["127.0.0.1", "::1"],
        "[::1]" => &["::1"],
        _ => &["127.0.0.1"],
    };
    candidates
        .iter()
        .filter_map(|ip| ip.parse().ok())
        .any(|ip| {
            TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(750))
                .is_ok()
        })
        .then(|| address.to_owned())
}

#[cfg(windows)]
pub(super) fn saved_address() -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            key: *mut c_void,
            subkey: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }
    let key: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings"
        .encode_utf16()
        .chain([0])
        .collect();
    let name: Vec<u16> = "ProxyServer".encode_utf16().chain([0]).collect();
    let mut buf = [0u16; 4096];
    let mut size = (buf.len() * 2) as u32;
    // Read only the configured server address, including when the proxy toggle is off.
    let status = unsafe {
        RegGetValueW(
            0x80000001u32 as i32 as isize as *mut c_void,
            key.as_ptr(),
            name.as_ptr(),
            2,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 || !size.is_multiple_of(2) {
        return None;
    }
    let text = String::from_utf16(buf.get(..size as usize / 2)?.strip_suffix(&[0])?).ok()?;
    detect(&text)
}

#[cfg(not(windows))]
pub(super) fn saved_address() -> Option<String> {
    None
}

#[derive(Default)]
pub(super) struct System {
    pub rules: String,
    pub bypass: String,
    pub automatic: bool,
}

impl System {
    pub(super) fn proxy(&self, url: &Url) -> Result<Option<Url>, String> {
        if self.automatic {
            return Err("Automatic Windows proxy scripts cannot be tested by this host.".into());
        }
        let host = url.host_str().unwrap_or_default();
        for pat in self
            .bypass
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            let pat = pat.to_ascii_lowercase();
            if host == pat
                || pat == "*"
                || (pat == "<local>" && !host.contains('.') && !host.contains(':'))
                || pat
                    .strip_prefix("*.")
                    .is_some_and(|s| host.ends_with(&format!(".{s}")))
            {
                return Ok(None);
            }
        }
        let rules = self.rules.trim();
        if rules.is_empty() {
            return Ok(None);
        }
        let raw = if rules.contains('=') {
            match rule(rules, url.scheme()) {
                Some(raw) => raw,
                None if rule(rules, "socks").is_some() => {
                    return Err("SOCKS proxy testing is unavailable.".into());
                }
                None => return Ok(None),
            }
        } else {
            rules
        };
        let error = || "Unsupported system proxy configuration.".to_owned();
        let endpoint = Url::parse(&format!("http://{}", http_prefix(raw))).map_err(|_| error())?;
        if !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.path() != "/"
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || endpoint.host().is_none()
        {
            return Err(error());
        }
        Ok(Some(endpoint))
    }
}

#[cfg(not(windows))]
pub(super) fn system() -> Result<System, String> {
    Err("System proxy detection requires Windows.".into())
}

#[cfg(windows)]
pub(super) fn system() -> Result<System, String> {
    use std::{ffi::c_void, ptr::null_mut};
    #[repr(C)]
    struct Config {
        detect: i32,
        script: *mut u16,
        proxy: *mut u16,
        bypass: *mut u16,
    }
    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpGetIEProxyConfigForCurrentUser(config: *mut Config) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalFree(ptr: *mut c_void) -> *mut c_void;
    }
    impl Drop for Config {
        fn drop(&mut self) {
            for ptr in [self.script, self.proxy, self.bypass] {
                if !ptr.is_null() {
                    // The WinHTTP API returns independently allocated strings owned by this call.
                    unsafe {
                        GlobalFree(ptr.cast());
                    }
                }
            }
        }
    }
    let mut config = Config {
        detect: 0,
        script: null_mut(),
        proxy: null_mut(),
        bypass: null_mut(),
    };
    // WinHTTP writes a BOOL and three nullable UTF-16 pointers into this C-layout value.
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) } == 0 {
        return Err("Could not read Windows proxy settings.".into());
    }
    let string = |ptr: *const u16| {
        if ptr.is_null() {
            return String::new();
        }
        // Both strings originate in this config and remain valid until it drops.
        unsafe {
            let mut n = 0;
            while *ptr.add(n) != 0 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(ptr, n))
        }
    };
    Ok(System {
        rules: string(config.proxy),
        bypass: string(config.bypass),
        automatic: !config.script.is_null() || (config.detect != 0 && config.proxy.is_null()),
    })
}
