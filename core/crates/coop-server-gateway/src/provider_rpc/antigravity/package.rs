use super::*;
use sha2::{Digest, Sha256};
use storage::Stage;
use tokio::io::AsyncWriteExt;

const LIMIT: u64 = 512 * 1024 * 1024;
pub(super) struct Release {
    pub(super) version: String,
    pub(super) sha: String,
    url: String,
    raw: bool,
    size: Option<u64>,
}

pub(super) fn select(agents: &[Value], platform: &str, target: Option<&str>) -> Result<Release> {
    let mut matching = agents.iter().filter(|a| a["id"] == "antigravity-acp");
    let agent = matching.next().ok_or_else(invalid)?;
    let version = field(agent, "version")?;
    let parts = version
        .split('.')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| invalid())?;
    if matching.next().is_some()
        || parts.len() != 3
        || (parts[0], parts[1]) < (1, 5)
        || !version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        || version.len() > 64
        || target.is_some_and(|t| t != version)
    {
        return Err(invalid());
    }
    let binary = &agent["distribution"]["binary"][platform];
    let sha = field(binary, "sha256")?;
    let url = field(binary, "archive")?;
    let (directory, filename, command) = match platform {
        "windows-x86_64" => (
            "windows-x64",
            "cli_windows_x64.exe",
            "./cli_windows_x64.exe",
        ),
        "windows-aarch64" => (
            "windows-arm",
            "cli_windows_arm64.exe",
            "./cli_windows_arm64.exe",
        ),
        "darwin-aarch64" => ("darwin-arm", "cli_mac_arm64.tar.gz", "./antigravity"),
        "darwin-x86_64" => ("darwin-x64", "cli_mac_x64.tar.gz", "./antigravity"),
        "linux-aarch64" => ("linux-arm", "cli_linux_arm64.tar.gz", "./antigravity"),
        "linux-x86_64" => ("linux-x64", "cli_linux_x64.tar.gz", "./antigravity"),
        _ => return Err(invalid()),
    };
    // Match the complete official GCS object name, without URL normalization or redirects.
    let prefix =
        format!("https://storage.googleapis.com/antigravity-public/antigravity-cli/{version}-");
    let suffix = format!("/{directory}/{filename}");
    let build = url
        .strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(&suffix))
        .ok_or_else(invalid)?;
    if build.is_empty()
        || build.len() > 32
        || !build.bytes().all(|b| b.is_ascii_digit())
        || binary["cmd"] != command
        || sha.len() != 64
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(invalid());
    }
    let size = binary
        .get("size")
        .map(|s| {
            s.as_u64()
                .filter(|n| (1..=LIMIT).contains(n))
                .ok_or_else(invalid)
        })
        .transpose()?;
    Ok(Release {
        version: version.into(),
        sha: sha.to_ascii_lowercase(),
        url: url.into(),
        raw: filename.ends_with(".exe"),
        size,
    })
}

async fn download(stage: &Stage, state: &watch::Sender<Value>) -> Result<()> {
    let response = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| invalid())?
        .get(&stage.release.url)
        .send()
        .await
        .map_err(|_| invalid())?;
    receive(stage, state, response).await
}

pub(super) async fn receive(
    stage: &Stage,
    state: &watch::Sender<Value>,
    mut response: reqwest::Response,
) -> Result<()> {
    let release = &stage.release;
    let total = response.content_length().or(release.size);
    if response.status() != reqwest::StatusCode::OK
        || total.is_some_and(|n| n == 0 || n > LIMIT)
        || release.size.is_some_and(|n| Some(n) != total)
    {
        return Err(invalid());
    }
    state.send_modify(|v| v["totalBytes"] = json!(total));
    let mut output = tokio::fs::File::create_new(stage.path.join("download"))
        .await
        .map_err(|_| invalid())?;
    let mut digest = Sha256::new();
    let mut size = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        let before = size;
        size += chunk.len() as u64;
        if size > total.unwrap_or(LIMIT) {
            return Err(invalid());
        }
        digest.update(&chunk);
        output.write_all(&chunk).await.map_err(|_| invalid())?;
        if size / 524288 != before / 524288 {
            state.send_modify(|s| s["downloadedBytes"] = json!(size));
        }
    }
    output.flush().await.map_err(|_| invalid())?;
    state.send_modify(|s| s["downloadedBytes"] = json!(size));
    verify_download(release, total, size, digest)
}

pub(super) fn verify_download(
    release: &Release,
    total: Option<u64>,
    size: u64,
    digest: Sha256,
) -> Result<()> {
    if size == 0
        || size > LIMIT
        || total.is_some_and(|n| n != size)
        || format!("{:x}", digest.finalize()) != release.sha
    {
        return Err(invalid());
    }
    Ok(())
}

async fn verify_version(stage: &Stage) -> Result<()> {
    // Reuse the guarded, bounded probe with its cache and profile confined to staging.
    let config = json!({"binaryPath":stage.runtime().join(storage::NAME),"homePath":stage.path});
    let reported = refresh_antigravity_version(&stage.path, "antigravity", &config)
        .await
        .ok_or_else(invalid)?;
    if reported.split('+').next() != Some(stage.release.version.as_str()) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn prepare(
    home: &Path,
    state: &watch::Sender<Value>,
    token: &CancellationToken,
    target: Option<&str>,
) -> Result<Stage> {
    let (agents, _) = tokio::select! {
        biased;
        _ = token.cancelled() => return Err(invalid()),
        result = acp_catalog::fetch_registry() => result?,
    };
    let release = select(&agents, &acp_catalog::target(), target)?;
    state.send_modify(|s| s["version"] = json!(release.version));
    let stage = Stage::new(home, release)?;
    tokio::select! {
        _ = token.cancelled() => return Err(invalid()),
        result = download(&stage, state) => result?,
    }
    state.send_modify(|s| s["phase"] = json!("extracting"));
    let cancel = token.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let stage = tokio::task::spawn_blocking(move || {
        let src = stage.path.join("download");
        let dest = stage.runtime().join(storage::NAME);
        if !install::plain(&src, false) || !install::plain(&stage.runtime(), true) {
            return Err(invalid());
        }
        if stage.release.raw {
            std::fs::rename(src, &dest).map_err(|_| invalid())?;
        } else {
            archive::extract(&src, &dest, &cancel)?;
        }
        if !install::plain(&dest, false) {
            return Err(invalid());
        }
        Ok(stage)
    })
    .await
    .map_err(|_| invalid())??;
    state.send_modify(|s| s["phase"] = json!("verifying"));
    tokio::select! {
        biased;
        _ = token.cancelled() => return Err(invalid()),
        result = verify_version(&stage) => result?,
    }
    stage.seal()?;
    Ok(stage)
}
