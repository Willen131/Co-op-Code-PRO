//! Windows uses UTF-16 environment strings. Keep whole search directories only.
use std::ffi::{OsStr, OsString};
use std::path::Path;

fn is_sccache(value: &OsStr) -> bool {
    let Some(raw) = value.to_str() else {
        return false;
    };
    let path = Path::new(value);
    !raw.contains(char::is_control)
        && !raw.ends_with(['/', '\\'])
        && (path.is_absolute() || path.file_name() == Some(value))
        && path
            .file_stem()
            .is_some_and(|s| s.eq_ignore_ascii_case("sccache"))
        && path
            .extension()
            .is_none_or(|ext| ext.eq_ignore_ascii_case("exe"))
}

/// Start from the OS settings needed by native providers. Only the selected
/// instance and its runtime may supply credentials and provider options.
pub fn provider_environment(
    overrides: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = [
        "PATH",
        "PATHEXT",
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USERPROFILE",
        "HOME",
        "HOMEDRIVE",
        "HOMEPATH",
        "APPDATA",
        "LOCALAPPDATA",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "SHELL",
        "USER",
        "USERNAME",
        "TERM",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "NODE_EXTRA_CA_CERTS",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "CARGO_BUILD_JOBS",
        "SCCACHE_DIR",
        "SCCACHE_CACHE_SIZE",
    ]
    .into_iter()
    .filter_map(|k| std::env::var_os(k).map(|v| (k.into(), v)))
    .collect();
    if let Some(wrapper) = std::env::var_os("RUSTC_WRAPPER").filter(|v| is_sccache(v)) {
        env.push(("RUSTC_WRAPPER".into(), wrapper));
    }
    for (name, value) in overrides {
        env.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
        env.push((name, value));
    }
    bound_path(&mut env);
    env
}

pub fn bound_path(env: &mut [(OsString, OsString)]) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let system_root = env.iter().find_map(|(key, value)| {
            (key.eq_ignore_ascii_case("SystemRoot") && std::path::Path::new(value).is_absolute())
                .then(|| std::path::PathBuf::from(value))
        });
        for (key, value) in env {
            if !key.eq_ignore_ascii_case("PATH")
                || value.encode_wide().take(PATH_LIMIT + 1).count() <= PATH_LIMIT
            {
                continue;
            }
            // Reserve the OS directories even when both occur after a long
            // toolchain PATH. Never shorten a directory or a quoted path.
            let mut prefix = OsString::new();
            if let Some(root) = &system_root
                && let Ok(dirs) = std::env::join_paths([root.join("System32"), root.clone()])
            {
                prefix.push(dirs);
                prefix.push(";");
            }
            let units: Vec<_> = prefix
                .encode_wide()
                .chain(value.encode_wide())
                .take(PATH_LIMIT + 1)
                .collect();
            *value = OsString::from_wide(path_prefix(&units));
        }
    }
    #[cfg(not(windows))]
    let _ = env;
}

#[cfg(any(windows, test))]
const PATH_LIMIT: usize = 30_720;

#[cfg(any(windows, test))]
fn path_prefix(units: &[u16]) -> &[u16] {
    if units.len() <= PATH_LIMIT {
        return units;
    }
    let mut quoted = false;
    let mut end = 0;
    for (pos, &unit) in units.iter().take(PATH_LIMIT + 1).enumerate() {
        if unit == u16::from(b'"') {
            quoted = !quoted;
        }
        if !quoted && unit == u16::from(b';') {
            end = pos;
        }
    }
    &units[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_roots_follow_the_selected_profile_without_duplicate_case_variants() {
        let inherited = provider_environment([]);
        for key in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ] {
            let base = inherited
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone());
            assert_eq!(base, std::env::var_os(key));
            let selected = provider_environment([
                (key.to_ascii_lowercase().into(), "other".into()),
                (key.into(), "selected".into()),
            ]);
            let values: Vec<_> = selected
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.to_string_lossy())
                .collect();
            assert_eq!(values, ["selected"]);
        }
    }

    #[test]
    fn only_bare_or_absolute_sccache_executables_pass() {
        for name in ["sccache", "ScCaChE.ExE"] {
            assert!(is_sccache(OsStr::new(name)));
            assert!(is_sccache(std::env::temp_dir().join(name).as_os_str()));
        }
        for name in [
            "foo-sccache",
            "sccache2",
            "sccache.exe.cmd",
            "sccache.ps1",
            "sccache.bat",
            "sccache.sh",
            "sccache.py",
            "sccache --arg",
            "sccache/",
            "./sccache",
            "sccache\n",
            "sccache\t.exe",
        ] {
            assert!(!is_sccache(OsStr::new(name)), "{name:?}");
        }
        assert!(!is_sccache(
            std::env::temp_dir().join("bad\rdir/sccache").as_os_str()
        ));
    }
    #[cfg(windows)]
    #[test]
    fn long_path_keeps_system_root_and_system32_without_splitting_a_directory() {
        let long = "a".repeat(PATH_LIMIT);
        let mut env = [
            (
                "Path".into(),
                format!(r#"D:\tools;"D:\{long};tail";%SystemRoot%\System32;%SystemRoot%"#).into(),
            ),
            ("SYSTEMROOT".into(), r"D:\Windows".into()),
        ];
        bound_path(&mut env);
        assert_eq!(env[0].1, r"D:\Windows\System32;D:\Windows;D:\tools");
        assert_eq!(env[1].1, r"D:\Windows");
    }

    #[test]
    fn preserves_whole_utf16_directories_including_quoted_semicolons() {
        let first = "🚀".repeat(PATH_LIMIT / 2);
        let input: Vec<_> = format!("{first};extra").encode_utf16().collect();
        assert_eq!(path_prefix(&input), &input[..PATH_LIMIT]);
        let input: Vec<_> = format!("bin;\"long;{first}\"").encode_utf16().collect();
        assert_eq!(path_prefix(&input), &input[..3]);
    }
}
