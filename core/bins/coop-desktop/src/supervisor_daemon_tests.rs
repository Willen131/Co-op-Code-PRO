use super::*;
use crate::supervisor::{STARTUP_IDLE_TIMEOUT, generate_bootstrap_secret_hex};
use std::path::PathBuf;

type Test = Result<(), Box<dyn std::error::Error>>;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!("lease-{}", generate_random_hex(4)));
        fs::create_dir_all(&root)?;
        Ok(Self(root))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn relocates_by_home_and_content_repairs_corruption_and_rejects_long_paths() -> Test {
    let dir = Sandbox::new()?;
    let source = dir.0.join("source");
    let home = dir.0.join("home");
    fs::create_dir(&home)?;
    fs::write(&source, b"first")?;
    let cache = dir.0.join("cache");
    let first = Image::stage(&cache, &home, &source)?;
    let path = first.path.clone();
    assert!(path.starts_with(&cache));
    assert_eq!(fs::read(&path)?, b"first");
    assert_ne!(file_id_for_test(&source)?, first.id);
    assert!(fs::write(&path, b"not allowed").is_err());
    assert_eq!(Image::stage(&cache, &home, &source)?.id, first.id);
    drop(first);
    fs::write(&path, b"wrong")?;
    assert_eq!(Image::stage(&cache, &home, &source)?.path, path);
    assert_eq!(fs::read(&path)?, b"first");
    assert_ne!(Image::stage(&cache, &dir.0, &source)?.path, path);
    fs::write(&source, b"second")?;
    assert_ne!(Image::stage(&cache, &home, &source)?.path, path);
    assert!(Image::stage(&cache.join("x".repeat(240)), &home, &source).is_err());
    Ok(())
}

#[test]
fn interrupted_image_staging_removes_only_its_temporary_copy() -> Test {
    let dir = Sandbox::new()?;
    let source = dir.0.join("source");
    let cache = dir.0.join("cache");
    let home = dir.0.join("home");
    fs::create_dir(&home)?;
    fs::write(&source, b"server")?;
    let path = Image::stage(&cache, &home, &source)?.path;
    fs::remove_file(&path)?;
    let slot = path.parent().ok_or("missing cache directory")?;
    let unrelated = slot.join("unrelated.tmp");
    fs::write(&unrelated, b"keep")?;
    let cancelled = || fs::read_dir(slot).is_ok_and(|items| items.count() > 1);
    let result = Image::stage_while_active(&cache, &home, &source, &cancelled);
    let Err(error) = result else {
        return Err("unexpected completed staging".into());
    };
    assert_eq!(error.to_string(), "server relocation cancelled");
    assert_eq!(fs::read_dir(slot)?.count(), 1);
    assert_eq!(fs::read(unrelated)?, b"keep");
    Ok(())
}

#[test]
fn image_gc_preserves_active_pinned_unrelated_and_unverified_files() -> Test {
    let dir = Sandbox::new()?;
    let source = dir.0.join("source");
    let cache = dir.0.join("cache");
    let home = dir.0.join("home");
    fs::create_dir(&home)?;
    let stage = |data: &[u8]| -> io::Result<Image> {
        fs::write(&source, data)?;
        Image::stage(&cache, &home, &source)
    };
    let previous = stage(b"old")?;
    let old = previous.path.clone();
    let legacy = cache
        .join(crate::boot_paths::normalize_home_hash(&home))
        .join(&previous.digest);
    fs::create_dir_all(&legacy)?;
    fs::copy(&old, legacy.join("coop-server.exe"))?;
    let pinned = stage(b"other launch")?;
    let mixed = stage(b"unknown contents")?.path;
    fs::write(mixed.with_file_name("keep.txt"), b"keep")?;
    let corrupt = stage(b"corrupt")?.path;
    fs::write(&corrupt, b"unverified")?;
    let other = Image::stage(&cache, &dir.0, &source)?.path;
    let current = stage(b"current")?;
    let active = current.path.clone();
    let id = current.id;
    let parts: Vec<_> = active
        .strip_prefix(&cache)?
        .iter()
        .map(|part| part.len())
        .collect();
    assert_eq!(parts, [24, 24, "coop-server.exe".len()]);
    assert_eq!(current.digest.len(), 64);
    assert_eq!(
        current.legacy(&home, &previous.digest)?.path,
        legacy.join("coop-server.exe")
    );
    assert!(current.legacy(&home, &current.digest).is_err());
    assert!(old.exists(), "staging alone must never collect old images");
    drop(previous);
    drop(current);

    image::collect_history(&cache, &home, id);
    assert!(!old.parent().ok_or("missing old directory")?.exists());
    assert!(!legacy.exists());
    assert_eq!(fs::read(active)?, b"current");
    assert_eq!(fs::read(&pinned.path)?, b"other launch");
    assert_eq!(fs::read(mixed)?, b"unknown contents");
    assert_eq!(fs::read(corrupt)?, b"unverified");
    assert_eq!(fs::read(other)?, b"corrupt");
    Ok(())
}

fn file_id_for_test(path: &std::path::Path) -> io::Result<[u32; 3]> {
    image::file_id(&fs::File::open(path)?)
}

#[test]
fn private_lease_capability_is_separate_from_http_readiness_proof() -> Test {
    let key = generate_bootstrap_secret_hex();
    let scope = generate_random_hex(16);
    let cap = capability(&key, &scope)?;
    assert_ne!(cap, capability(&key, "other")?);
    assert_ne!(
        cap,
        crate::supervisor::compute_readiness_hmac(&key, &scope)?
    );
    assert_ne!(cap, key);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires COOP_DAEMON_TEST_SERVER and isolated COOP_CODE_HOME and COOP_SERVER_HOST_ROOT"]
async fn real_daemon_drop_adopt_authenticated_quit_and_upgrade() -> Test {
    let binary = std::env::var_os("COOP_DAEMON_TEST_SERVER")
        .ok_or("missing explicitly selected test binary")?;
    let cache =
        PathBuf::from(std::env::var_os("COOP_SERVER_HOST_ROOT").ok_or("missing isolated cache")?);
    let root = PathBuf::from(std::env::var_os("COOP_CODE_HOME").ok_or("missing isolated home")?);
    let home = root.join(generate_random_hex(4));
    fs::create_dir_all(&home)?;
    let sandbox = Sandbox(home);
    let config = SupervisorConfig::localhost_default(binary.into(), sandbox.0.clone(), 0);
    let mut first = BackendSupervisor::new(config.clone())?;
    let info = first.start_and_wait_ready(STARTUP_IDLE_TIMEOUT).await?;
    let path = sandbox.0.join("userdata/server-runtime.json");
    let bytes = fs::read(&path)?;
    let saved: Record = serde_json::from_slice(&bytes)?;
    assert!(saved.verify(&sandbox.0, first.host_scope()).is_some());
    assert!(saved.verify(&sandbox.0, "wrong").is_none());
    assert!(saved.verify(&root, first.host_scope()).is_none());
    assert!(!String::from_utf8_lossy(&bytes).contains(first.bootstrap_secret()));
    let orig = first.session_bootstrap_token().to_owned();
    let addr = SocketAddr::new(info.host.parse()?, info.bound_port);
    let initial =
        crate::boot_paths::exchange_desktop_bearer_token(addr, &orig, Duration::from_secs(5))
            .await?;
    let child = first.child.as_ref().ok_or("lost new child")?;
    assert!(child.image.path.starts_with(cache));
    assert!(saved.identity.matches(&child.process, &child.image));
    let mut tampered: serde_json::Value = serde_json::from_slice(&bytes)?;
    tampered["processCreationTime"] = 1.into();
    let fake: Record = serde_json::from_value(tampered.clone())?;
    assert!(!fake.identity.matches(&child.process, &child.image));
    assert!(fake.verify(&sandbox.0, first.host_scope()).is_none());
    drop(first);
    fs::write(&path, serde_json::to_vec(&tampered)?)?;
    let mut bad = BackendSupervisor::new(config.clone())?;
    assert!(matches!(
        bad.start_and_wait_ready(STARTUP_IDLE_TIMEOUT).await,
        Err(SupervisorError::AlreadyOwned { .. })
    ));
    fs::write(&path, bytes)?;
    let mut adopted = BackendSupervisor::new(config.clone())?;
    assert_eq!(
        adopted.start_and_wait_ready(STARTUP_IDLE_TIMEOUT).await?,
        info
    );
    assert_ne!(adopted.session_bootstrap_token(), orig);
    let fresh = crate::boot_paths::exchange_desktop_bearer_token(
        addr,
        adopted.session_bootstrap_token(),
        Duration::from_secs(5),
    )
    .await?;
    assert_ne!(initial, fresh);
    drop(adopted);
    let newer = sandbox.0.join("upgrade.exe");
    fs::copy(&config.server_binary, &newer)?;
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(&newer)?
        .write_all(b"upgrade")?;
    let mut upgraded = BackendSupervisor::new(SupervisorConfig {
        server_binary: newer,
        ..config
    })?;
    let replacement = upgraded.start_and_wait_ready(STARTUP_IDLE_TIMEOUT).await?;
    assert_ne!(replacement.pid, info.pid);
    let mut final_host = BackendSupervisor::new(upgraded.config.clone())?;
    drop(upgraded);
    assert_eq!(
        final_host
            .start_and_wait_ready(STARTUP_IDLE_TIMEOUT)
            .await?,
        replacement
    );
    final_host.shutdown_async().await?;
    assert!(!path.exists());
    assert!(!coop_sqlite::owner_lock::is_state_dir_owned(
        &sandbox.0.join("userdata")
    ));
    Ok(())
}
