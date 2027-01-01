//! Security and concurrency integration tests for shared home pointer resolution.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;

use coop_sqlite::{
    HOME_POINTER_FILE, HomeEnvSnapshot, HomeResolution, HomeSource, prepare_default_home_from,
    read_home_pointer, resolve_default_home_dir_from, write_home_pointer_atomic,
};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = normalized_temp_base();
        let pid = std::process::id();
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("coop-home-pointer-sec-{label}-{pid}-{seq}"));
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { root: dir }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn normalized_temp_base() -> PathBuf {
    let raw = std::env::temp_dir();
    let Ok(canonical) = fs::canonicalize(&raw) else {
        return raw;
    };
    #[cfg(windows)]
    if let Some(stripped) = canonical.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        let candidate = PathBuf::from(stripped);
        if candidate.is_absolute() {
            return candidate;
        }
    }
    canonical
}

struct HomeFixture {
    sandbox: TempSandbox,
    profile: PathBuf,
    pro_home: PathBuf,
    local_app_data: PathBuf,
    legacy_home: PathBuf,
}

impl HomeFixture {
    fn new(label: &str) -> io::Result<Self> {
        let sandbox = TempSandbox::new(label)?;
        let profile = sandbox.path().join("profile");
        let pro_home = profile.join(".coop-code");
        let local_app_data = sandbox.path().join("local");
        let legacy_home = local_app_data.join("CoopCodeOffline");
        fs::create_dir_all(&profile)?;
        fs::create_dir_all(&local_app_data)?;
        Ok(Self {
            sandbox,
            profile,
            pro_home,
            local_app_data,
            legacy_home,
        })
    }

    fn seed_legacy_data(&self) -> io::Result<()> {
        let userdata = self.legacy_home.join("userdata");
        fs::create_dir_all(&userdata)?;
        fs::write(
            userdata.join("settings.json"),
            r#"{"providerInstances":{"legacy":{}}}"#,
        )
    }

    fn write_pointer_bytes(&self, bytes: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.pro_home)?;
        fs::write(self.pro_home.join(HOME_POINTER_FILE), bytes)
    }

    fn write_pointer_json(&self, value: &Value) -> io::Result<()> {
        self.write_pointer_bytes(value.to_string().as_bytes())
    }

    fn env(&self) -> HomeEnvSnapshot {
        HomeEnvSnapshot {
            is_windows: true,
            coop_code_home: None,
            user_profile: Some(self.profile.clone()),
            home: None,
            local_app_data: Some(self.local_app_data.clone()),
            app_data: None,
        }
    }
}

fn assert_no_tmp_files(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        assert!(
            !text.contains(".tmp"),
            "unexpected temporary file left in {}: {text}",
            dir.display()
        );
    }
    Ok(())
}

fn assert_ignored_fallback_and_self_heals(fixture: &HomeFixture) -> TestResult {
    let env = fixture.env();
    let pointer_path = fixture.pro_home.join(HOME_POINTER_FILE);
    let raw_before = fs::read(&pointer_path)?;

    assert_eq!(read_home_pointer(&fixture.pro_home), None);
    let expected_adopted = HomeResolution {
        path: fixture.legacy_home.clone(),
        source: HomeSource::LegacyAdopted,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected_adopted);
    assert_eq!(fs::read(&pointer_path)?, raw_before);

    assert_eq!(prepare_default_home_from(&env), expected_adopted);

    let expected_healed = HomeResolution {
        path: fixture.legacy_home.clone(),
        source: HomeSource::HomePointer,
    };
    assert_eq!(
        read_home_pointer(&fixture.pro_home),
        Some(expected_healed.clone())
    );
    assert_eq!(resolve_default_home_dir_from(&env), expected_healed);
    assert_no_tmp_files(&fixture.pro_home)?;
    Ok(())
}

#[test]
fn corrupted_pointers_are_ignored_and_self_heal() -> TestResult {
    let payloads: &[(&str, &[u8])] = &[
        ("broken-json", br#"{"homeDir":"#),
        ("empty", b""),
        ("invalid-utf8", &[0xff, 0xfe, 0x00, 0x80]),
        ("non-object", b"[]"),
        ("missing-key", b"{}"),
        ("non-string", br#"{"homeDir":42}"#),
        ("blank", br#"{"homeDir":"   "}"#),
    ];

    for (label, bytes) in payloads {
        let fixture = HomeFixture::new(label)?;
        fixture.seed_legacy_data()?;
        fixture.write_pointer_bytes(bytes)?;
        assert_ignored_fallback_and_self_heals(&fixture)?;
    }

    let no_legacy = HomeFixture::new("corrupt-pro-default")?;
    no_legacy.write_pointer_bytes(b"{corrupt")?;
    assert_eq!(read_home_pointer(&no_legacy.pro_home), None);
    assert_eq!(
        resolve_default_home_dir_from(&no_legacy.env()),
        HomeResolution {
            path: no_legacy.pro_home.clone(),
            source: HomeSource::ProDefault,
        }
    );

    let oversized = HomeFixture::new("oversized")?;
    oversized.seed_legacy_data()?;
    let padding = "x".repeat(256 * 1024 + 64);
    let huge = format!(r#"{{"homeDir":"{padding}"}}"#);
    oversized.write_pointer_bytes(huge.as_bytes())?;
    assert_ignored_fallback_and_self_heals(&oversized)?;
    Ok(())
}

#[test]
fn unwritable_pointer_does_not_block_legacy_startup() -> TestResult {
    let fixture = HomeFixture::new("blocked-lock")?;
    fixture.seed_legacy_data()?;
    fs::create_dir_all(fixture.pro_home.join("home-pointer.lock"))?;
    let selected = prepare_default_home_from(&fixture.env());
    assert_eq!(selected.source, HomeSource::LegacyAdopted);
    assert_eq!(selected.path, fixture.legacy_home);
    assert!(!fixture.pro_home.join(HOME_POINTER_FILE).try_exists()?);
    assert_no_tmp_files(&fixture.pro_home)?;
    Ok(())
}

#[test]
fn relative_parent_missing_and_file_pointers_are_ignored_and_self_heal() -> TestResult {
    for case in ["relative", "parent-traversal", "missing", "regular-file"] {
        let fixture = HomeFixture::new(case)?;
        fixture.seed_legacy_data()?;
        let bad_target = match case {
            "relative" => {
                fs::create_dir_all(fixture.pro_home.join("relative-home"))?;
                PathBuf::from("relative-home")
            }
            "parent-traversal" => {
                let real_target = fixture.sandbox.path().join("real-target");
                let sibling = fixture.sandbox.path().join("sibling");
                fs::create_dir_all(&real_target)?;
                fs::create_dir_all(&sibling)?;
                sibling.join("..").join("real-target")
            }
            "missing" => fixture.sandbox.path().join("does-not-exist"),
            _ => {
                let file_path = fixture.sandbox.path().join("target-file.txt");
                fs::write(&file_path, b"not-a-dir")?;
                file_path
            }
        };

        assert!(write_home_pointer_atomic(&fixture.pro_home, &bad_target).is_err());
        fixture.write_pointer_json(&json!({ "homeDir": bad_target }))?;
        assert_ignored_fallback_and_self_heals(&fixture)?;

        let without_legacy = HomeFixture::new("no-legacy-bad-target")?;
        without_legacy.write_pointer_json(&json!({ "homeDir": bad_target }))?;
        assert_eq!(read_home_pointer(&without_legacy.pro_home), None);
        assert_eq!(
            resolve_default_home_dir_from(&without_legacy.env()),
            HomeResolution {
                path: without_legacy.pro_home.clone(),
                source: HomeSource::ProDefault,
            }
        );
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn try_create_dir_symlink(link: &Path, target: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_dir(target, link);

    match result {
        Ok(()) => Ok(true),
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(1314) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(any(unix, windows))]
fn try_create_file_symlink(link: &Path, target: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_file(target, link);

    match result {
        Ok(()) => Ok(true),
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(1314) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn create_windows_junction(link: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use std::process::Command;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

    let output = Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "mklink /J failed ({}): stdout={stdout:?} stderr={stderr:?}",
            output.status
        )));
    }
    let meta = fs::symlink_metadata(link)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Err(io::Error::other(format!(
            "junction at {} lacks reparse point attribute",
            link.display()
        )));
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn verify_link_target_and_ancestor_rejected(
    label: &str,
    make_link: impl Fn(&Path, &Path) -> io::Result<bool>,
) -> TestResult {
    let direct = HomeFixture::new(&format!("{label}-direct"))?;
    direct.seed_legacy_data()?;
    let real_target = direct.sandbox.path().join("real-target");
    fs::create_dir_all(&real_target)?;
    let link_target = direct.sandbox.path().join("link-target");
    if !make_link(&link_target, &real_target)? {
        return Ok(());
    }
    assert!(write_home_pointer_atomic(&direct.pro_home, &link_target).is_err());
    // Unix lstat follows a directory symlink if its name ends in a separator.
    #[cfg(unix)]
    for suffix in ["/", "//", "/."] {
        let path = format!("{}{suffix}", link_target.display());
        assert!(write_home_pointer_atomic(&direct.pro_home, Path::new(&path)).is_err());
        direct.write_pointer_json(&json!({ "homeDir": path }))?;
        assert!(read_home_pointer(&direct.pro_home).is_none());
    }
    direct.write_pointer_json(&json!({ "homeDir": link_target }))?;
    assert_ignored_fallback_and_self_heals(&direct)?;

    let ancestor = HomeFixture::new(&format!("{label}-ancestor"))?;
    ancestor.seed_legacy_data()?;
    let real_parent = ancestor.sandbox.path().join("real-parent");
    let real_leaf = real_parent.join("nested").join("leaf");
    fs::create_dir_all(&real_leaf)?;
    let link_parent = ancestor.sandbox.path().join("link-parent");
    if !make_link(&link_parent, &real_parent)? {
        return Ok(());
    }
    let via_linked_ancestor = link_parent.join("nested").join("leaf");
    assert!(write_home_pointer_atomic(&ancestor.pro_home, &via_linked_ancestor).is_err());
    ancestor.write_pointer_json(&json!({ "homeDir": via_linked_ancestor }))?;
    assert_ignored_fallback_and_self_heals(&ancestor)?;

    // Rejection must also hold during auto-detection. A populated candidate
    // reached through the same junction must not be adopted on the second pass.
    let linked_legacy = HomeFixture::new(&format!("{label}-legacy"))?;
    let outside = linked_legacy.sandbox.path().join("outside");
    fs::create_dir_all(outside.join("userdata"))?;
    fs::write(
        outside.join("userdata/settings.json"),
        r#"{"agentPresets":[{}]}"#,
    )?;
    if make_link(&linked_legacy.legacy_home, &outside)? {
        let result = prepare_default_home_from(&linked_legacy.env());
        assert_eq!(result.source, HomeSource::ProDefault);
        assert!(!linked_legacy.pro_home.try_exists()?);
    }

    let nested = HomeFixture::new(&format!("{label}-userdata"))?;
    fs::create_dir_all(&nested.legacy_home)?;
    if make_link(&nested.legacy_home.join("userdata"), &outside.join("userdata"))? {
        nested.write_pointer_json(&json!({"homeDir": nested.legacy_home}))?;
        assert_eq!(read_home_pointer(&nested.pro_home), None);
        assert_eq!(prepare_default_home_from(&nested.env()).source, HomeSource::ProDefault);
        assert!(write_home_pointer_atomic(&nested.pro_home, &nested.legacy_home).is_err());
    }

    let linked_pro = HomeFixture::new(&format!("{label}-pro-home"))?;
    let real_pro = linked_pro.sandbox.path().join("real-pro");
    let valid_target = linked_pro.sandbox.path().join("valid-target");
    fs::create_dir_all(&real_pro)?;
    fs::create_dir_all(&valid_target)?;
    fs::write(
        real_pro.join(HOME_POINTER_FILE),
        json!({ "homeDir": valid_target }).to_string(),
    )?;
    if !make_link(&linked_pro.pro_home, &real_pro)? {
        return Ok(());
    }
    assert_eq!(read_home_pointer(&linked_pro.pro_home), None);
    assert!(write_home_pointer_atomic(&linked_pro.pro_home, &valid_target).is_err());
    assert_eq!(
        resolve_default_home_dir_from(&linked_pro.env()),
        HomeResolution {
            path: linked_pro.local_app_data.join("Co-op Code"),
            source: HomeSource::Fallback,
        }
    );
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn symlink_target_ancestor_and_pointer_file_are_rejected() -> TestResult {
    verify_link_target_and_ancestor_rejected("symlink", try_create_dir_symlink)?;

    let fixture = HomeFixture::new("symlink-pointer-file")?;
    fixture.seed_legacy_data()?;
    fs::create_dir_all(&fixture.pro_home)?;
    let real_target = fixture.sandbox.path().join("real-target");
    fs::create_dir_all(&real_target)?;
    let outside_pointer = fixture.sandbox.path().join("outside-pointer.json");
    let outside_payload = json!({ "homeDir": real_target }).to_string();
    fs::write(&outside_pointer, &outside_payload)?;

    let sidecar = fixture.legacy_home.join("userdata/statev2.sqlite-wal");
    if try_create_file_symlink(&sidecar, &outside_pointer)? {
        assert!(!coop_sqlite::has_real_user_data(&fixture.legacy_home));
        assert!(write_home_pointer_atomic(&fixture.pro_home, &fixture.legacy_home).is_err());
        fs::remove_file(sidecar)?;
    }

    let pointer_link = fixture.pro_home.join(HOME_POINTER_FILE);
    if try_create_file_symlink(&pointer_link, &outside_pointer)? {
        let env = fixture.env();
        let expected = HomeResolution {
            path: fixture.legacy_home.clone(),
            source: HomeSource::LegacyAdopted,
        };
        assert_eq!(read_home_pointer(&fixture.pro_home), None);
        assert_eq!(resolve_default_home_dir_from(&env), expected);
        assert!(write_home_pointer_atomic(&fixture.pro_home, &fixture.legacy_home).is_err());
        assert_eq!(prepare_default_home_from(&env), expected);
        assert_eq!(fs::read_to_string(&outside_pointer)?, outside_payload);
        assert_no_tmp_files(&fixture.pro_home)?;
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_junction_target_and_ancestor_are_rejected_and_self_heal() -> TestResult {
    verify_link_target_and_ancestor_rejected("junction", |link, target| {
        create_windows_junction(link, target)?;
        Ok(true)
    })
}

#[test]
fn isolated_mode_is_case_insensitive_and_prevents_legacy_adoption() -> TestResult {
    for mode in ["isolated", "ISOLATED", "Isolated", "iSoLaTeD"] {
        let fixture = HomeFixture::new(mode)?;
        fixture.seed_legacy_data()?;
        let payload = json!({ "mode": mode, "homeDir": "ignored-relative" }).to_string();
        fixture.write_pointer_bytes(payload.as_bytes())?;

        let expected = HomeResolution {
            path: fixture.pro_home.clone(),
            source: HomeSource::HomePointer,
        };
        assert_eq!(read_home_pointer(&fixture.pro_home), Some(expected.clone()));
        assert_eq!(resolve_default_home_dir_from(&fixture.env()), expected);
        assert_eq!(prepare_default_home_from(&fixture.env()), expected);
        assert_eq!(
            fs::read_to_string(fixture.pro_home.join(HOME_POINTER_FILE))?,
            payload
        );
    }

    let non_isolated = HomeFixture::new("non-isolated-mode")?;
    non_isolated.seed_legacy_data()?;
    non_isolated.write_pointer_json(&json!({ "mode": "legacy" }))?;
    assert_ignored_fallback_and_self_heals(&non_isolated)?;
    Ok(())
}

#[test]
fn coop_code_home_has_highest_precedence_and_never_writes_pointer() -> TestResult {
    let fresh = HomeFixture::new("env-fresh")?;
    fresh.seed_legacy_data()?;
    let explicit_home = fresh.sandbox.path().join("explicit-home");
    let mut env = fresh.env();
    env.coop_code_home = Some(explicit_home.clone());
    let expected = HomeResolution {
        path: explicit_home,
        source: HomeSource::EnvVar,
    };
    assert_eq!(resolve_default_home_dir_from(&env), expected);
    assert_eq!(prepare_default_home_from(&env), expected);
    assert!(!fresh.pro_home.try_exists()?);
    assert!(!fresh.pro_home.join(HOME_POINTER_FILE).try_exists()?);
    assert!(!fresh.pro_home.join("home-pointer.lock").try_exists()?);

    let existing = HomeFixture::new("env-existing")?;
    existing.seed_legacy_data()?;
    let pinned_target = existing.sandbox.path().join("pinned-target");
    fs::create_dir_all(&pinned_target)?;
    let env_override = existing.sandbox.path().join("env-override");
    let mut override_env = existing.env();
    override_env.coop_code_home = Some(env_override.clone());
    let expected_override = HomeResolution {
        path: env_override,
        source: HomeSource::EnvVar,
    };

    let states = [
        json!({ "homeDir": pinned_target }).to_string(),
        json!({ "mode": "ISOLATED" }).to_string(),
        String::from("{corrupt"),
    ];
    for raw in states {
        existing.write_pointer_bytes(raw.as_bytes())?;
        assert_eq!(
            resolve_default_home_dir_from(&override_env),
            expected_override
        );
        assert_eq!(prepare_default_home_from(&override_env), expected_override);
        assert_eq!(
            fs::read_to_string(existing.pro_home.join(HOME_POINTER_FILE))?,
            raw
        );
    }
    Ok(())
}

#[test]
fn concurrent_write_home_pointer_atomic_is_intact_and_leaves_no_tmp() -> TestResult {
    const THREADS: usize = 8;
    const ROUNDS: usize = 5;

    for round in 0..ROUNDS {
        let fixture = HomeFixture::new(&format!("concurrent-{round}"))?;
        if round % 2 == 1 {
            fixture.write_pointer_bytes(b"{corrupt")?;
        }
        let mut candidates = Vec::with_capacity(THREADS);
        for idx in 0..THREADS {
            let dir = fixture.sandbox.path().join(format!("candidate-{idx}"));
            fs::create_dir_all(&dir)?;
            candidates.push(dir);
        }
        let late_candidate = fixture.sandbox.path().join("late-candidate");
        fs::create_dir_all(&late_candidate)?;

        let barrier = Arc::new(Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);
        for candidate in &candidates {
            let gate = Arc::clone(&barrier);
            let pro_home = fixture.pro_home.clone();
            let target = candidate.clone();
            handles.push(thread::spawn(move || -> io::Result<()> {
                gate.wait();
                write_home_pointer_atomic(&pro_home, &target)
            }));
        }

        for handle in handles {
            handle
                .join()
                .map_err(|_| io::Error::other("concurrent pointer writer thread panicked"))??;
        }

        let pointer_path = fixture.pro_home.join(HOME_POINTER_FILE);
        let raw = fs::read(&pointer_path)?;
        let parsed: Value = serde_json::from_slice(&raw)?;
        let home_dir_str = parsed
            .get("homeDir")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::other("missing homeDir string in pointer JSON"))?;
        let adopted_at = parsed
            .get("adoptedAt")
            .and_then(Value::as_str)
            .ok_or_else(|| io::Error::other("missing adoptedAt string in pointer JSON"))?;
        let sqlite = rusqlite::Connection::open_in_memory()?;
        let valid_time: bool =
            sqlite.query_row("SELECT julianday(?1) IS NOT NULL", [adopted_at], |row| {
                row.get(0)
            })?;
        assert!(valid_time && adopted_at.contains('T') && adopted_at.ends_with('Z'));

        let winner = PathBuf::from(home_dir_str);
        assert!(
            candidates.contains(&winner),
            "winner {} was not one of the concurrent candidates",
            winner.display()
        );
        assert_eq!(
            read_home_pointer(&fixture.pro_home),
            Some(HomeResolution {
                path: winner.clone(),
                source: HomeSource::HomePointer,
            })
        );

        write_home_pointer_atomic(&fixture.pro_home, &late_candidate)?;
        assert_eq!(fs::read(&pointer_path)?, raw);
        assert_eq!(
            read_home_pointer(&fixture.pro_home),
            Some(HomeResolution {
                path: winner,
                source: HomeSource::HomePointer,
            })
        );

        assert_no_tmp_files(&fixture.pro_home)?;
        for entry in fs::read_dir(&fixture.pro_home)? {
            let entry = entry?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            assert!(
                text == HOME_POINTER_FILE || text == "home-pointer.lock",
                "unexpected leftover entry in {}: {text}",
                fixture.pro_home.display()
            );
        }
    }
    Ok(())
}
