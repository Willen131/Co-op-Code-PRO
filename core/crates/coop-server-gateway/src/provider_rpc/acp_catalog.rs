//! Read the ACP registry and reserve existing platform-specific installations.
use super::*;
use std::{
    collections::HashMap,
    fs,
    time::{Duration, Instant},
};

const URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const LIMIT: usize = 1024 * 1024;

fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
        && !id.ends_with('.')
}
fn valid_url(s: &str) -> bool {
    s.len() <= 2048
        && reqwest::Url::parse(s).is_ok_and(|u| {
            u.scheme() == "https" && u.username().is_empty() && u.password().is_none()
        })
}
fn rank(agent: &Value, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(100);
    }
    let id = agent["id"].as_str()?.to_lowercase();
    let name = agent["name"].as_str()?.to_lowercase();
    if id == query || name == query {
        return Some(0);
    }
    if id.starts_with(query) || name.starts_with(query) {
        return Some(10);
    }
    let identity = format!("{id} {name}");
    let words = identity.split(|c: char| !c.is_ascii_alphanumeric());
    let terms = query.split_whitespace();
    if terms
        .clone()
        .all(|t| words.clone().any(|w| w.starts_with(t)))
    {
        return Some(20);
    }
    if terms.clone().all(|t| identity.contains(t)) {
        return Some(30);
    }
    let authors = agent["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if terms.clone().all(|t| authors.contains(t)) {
        return Some(40);
    }
    let haystack = format!(
        "{identity} {authors} {}",
        agent["description"].as_str()?.to_lowercase()
    );
    terms.clone().all(|t| haystack.contains(t)).then_some(50)
}
pub(super) fn target() -> String {
    format!(
        "{}-{}",
        if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        },
        std::env::consts::ARCH
    )
}
fn binary(agent: &Value) -> Option<(String, &Value)> {
    let platform = target();
    let map = agent["distribution"]["binary"].as_object()?;
    let (key, v) = map.get_key_value(&platform).or_else(|| {
        if platform == "windows-aarch64" {
            map.get_key_value("windows-x86_64")
        } else {
            None
        }
    })?;
    if !valid_url(v["archive"].as_str()?) || v["cmd"].as_str()?.trim().is_empty() {
        return None;
    }
    Some((key.clone(), v))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

pub(super) fn resolve(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return is_executable_file(path).then(|| path.to_owned());
    }
    if name.contains(['/', '\\', ':']) {
        return None;
    }
    let suffixes: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd"]
    } else {
        &[""]
    };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .find_map(|p| {
            suffixes
                .iter()
                .map(|suffix| p.join(format!("{name}{suffix}")))
                .find(|candidate| is_executable_file(candidate))
        })
}

fn row(agent: &Value, npm: bool, uv: bool) -> Option<Value> {
    let id = agent["id"].as_str()?;
    let name = agent["name"].as_str()?.trim();
    let version = agent["version"].as_str()?.trim();
    if !valid_id(id)
        || name.is_empty()
        || name.len() > 160
        || version.is_empty()
        || version.len() > 128
    {
        return None;
    }
    let (kind, integrity) = if let Some((_, v)) = binary(agent) {
        let hashed = v["sha256"]
            .as_str()
            .is_some_and(|v| v.len() == 64 && v.bytes().all(|c| c.is_ascii_hexdigit()));
        ("binary", if hashed { "sha256" } else { "registry" })
    } else if npm
        && agent["distribution"]["npx"]["package"]
            .as_str()
            .is_some_and(|s| {
                s.rsplit_once('@')
                    .is_some_and(|(pkg, version)| !pkg.is_empty() && !version.is_empty())
            })
    {
        ("npx", "registry")
    } else if uv
        && agent["distribution"]["uvx"]["package"]
            .as_str()
            .is_some_and(|s| s.contains("=="))
    {
        ("uvx", "registry")
    } else {
        return None;
    };
    let authors = agent["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| s.len() <= 256)
        .take(16)
        .collect::<Vec<_>>();
    let url = |key: &str| agent[key].as_str().filter(|s| valid_url(s));
    Some(
        json!({"id":id,"name":name,"version":version,"description":agent["description"].as_str()?.chars().take(1024).collect::<String>(),
        "authors":authors,"license":agent["license"].as_str().filter(|s|s.len()<=128),"website":url("website"),"repository":url("repository"),"icon":url("icon"),
        "distribution":kind,"integrity":integrity}),
    )
}

fn decode(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut doc: Value =
        serde_json::from_slice(bytes).map_err(|_| bad("Invalid registry index."))?;
    let agents = doc["agents"]
        .as_array_mut()
        .filter(|a| a.len() <= 512)
        .ok_or_else(|| bad("Invalid registry agents."))?;
    Ok(std::mem::take(agents))
}
fn cache(home: &Path) -> Result<Vec<Value>> {
    let file = home.join("caches/acp-registry/registry.json");
    if !install::plain(&file, false) || !file.metadata().is_ok_and(|m| m.len() <= LIMIT as u64) {
        return Err(unavailable("Registry unavailable."));
    }
    decode(&fs::read(file).map_err(|_| unavailable("Registry unavailable."))?)
}

async fn registry(home: &Path) -> Result<Vec<Value>> {
    if let Ok(cached) = cache(home) {
        return Ok(cached);
    }
    let (rows, bytes) = fetch_registry().await?;
    let dir = home.join("caches/acp-registry");
    if fs::create_dir_all(&dir).is_ok()
        && install::plain(&dir, true)
        && install::plain(&home.join("caches"), true)
    {
        let path = dir.join(format!(".registry-{}", crate::random_hex(12)));
        if fs::write(&path, bytes).is_ok() && fs::rename(&path, dir.join("registry.json")).is_err()
        {
            let _ = fs::remove_file(path);
        }
    }
    Ok(rows)
}

// Installation must use a fresh manifest from the official, non-redirecting endpoint.
pub(super) async fn fetch_registry() -> Result<(Vec<Value>, Vec<u8>)> {
    let fail = || unavailable("Registry unavailable.");
    let mut reply = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| fail())?
        .get(URL)
        .send()
        .await
        .map_err(|_| fail())?;
    if reply.status() != reqwest::StatusCode::OK {
        return Err(fail());
    }
    let mut bytes = vec![];
    while let Some(chunk) = reply.chunk().await.map_err(|_| fail())? {
        if bytes.len() + chunk.len() > LIMIT {
            return Err(fail());
        }
        bytes.extend_from_slice(&chunk);
    }
    let rows = decode(&bytes)?;
    Ok((rows, bytes))
}

pub(super) async fn search(home: &Path, input: &Value) -> Result<Value> {
    let query = input["query"]
        .as_str()
        .filter(|s| s.chars().count() <= 120)
        .ok_or_else(|| bad("Invalid registry query."))?
        .trim()
        .to_lowercase();
    let limit = match input.get("limit") {
        None => 20,
        Some(n) => n
            .as_u64()
            .filter(|v| (1..=512).contains(v))
            .ok_or_else(|| bad("Invalid registry limit."))?,
    };
    let npm = resolve("npm").is_some();
    let uv = resolve("uv").is_some();
    let mut rows = registry(home)
        .await?
        .iter()
        .filter_map(|a| {
            let value = row(a, npm, uv)?;
            Some((
                (
                    rank(a, &query)?,
                    value["name"].as_str()?.to_lowercase(),
                    value["id"].as_str()?.to_owned(),
                ),
                value,
            ))
        })
        .collect::<Vec<_>>();
    rows.sort_by(|l, r| l.0.cmp(&r.0));
    Ok(json!({"agents":rows.into_iter().take(limit as usize).map(|(_,v)|v).collect::<Vec<_>>()}))
}

fn root(home: &Path, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        return Err(bad("Invalid registry agent id."));
    }
    let tools = home.join("tools");
    let dir = tools.join(id);
    for d in [&tools, &dir] {
        if d.exists() && !install::plain(d, true) {
            return Err(denied());
        }
    }
    Ok(dir)
}

pub(super) fn installed(home: &Path, id: &str) -> Result<(PathBuf, Value, String)> {
    let agent = cache(home)?
        .into_iter()
        .find(|v| v["id"] == id)
        .ok_or_else(|| bad("Unknown ACP registry agent."))?;
    let version = field(&agent, "version")?;
    if version.len() > 128
        || version.ends_with('.')
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(denied());
    }
    let (platform, binary) =
        binary(&agent).ok_or_else(|| unavailable("No managed binary for this platform."))?;
    let dir = root(home, id)?.join(version);
    let mut path = dir.join(platform);
    if !install::plain(&dir, true) || !install::plain(&path, true) {
        return Err(unavailable("Managed binary not installed."));
    }
    let command = field(binary, "cmd")?.replace('\\', "/");
    for part in command.strip_prefix("./").unwrap_or(&command).split('/') {
        if part.is_empty() || part.ends_with(['.', ' ']) || part.contains([':', '\0']) {
            return Err(denied());
        }
        path.push(part);
        if !install::plain(&path, true) && !install::plain(&path, false) {
            return Err(denied());
        }
    }
    if !install::plain(&path, false) {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !path
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        {
            return Err(denied());
        }
    }
    Ok((path, binary.clone(), version.to_owned()))
}

#[derive(Default)]
pub(super) struct Reservations(Mutex<HashMap<String, Instant>>);
impl Reservations {
    pub(super) fn prepare(&self, home: &Path, id: &str) -> Result<Value> {
        let mut pending = self.0.lock();
        let (_, _, version) = installed(home, id)?;
        pending.retain(|_, until| *until > Instant::now());
        pending.insert(id.into(), Instant::now() + Duration::from_secs(30));
        Ok(json!({"agentId":id,"version":version,"distribution":"binary","prepared":true}))
    }
    pub(super) fn uninstall(
        &self,
        home: &Path,
        id: &str,
        settings: &SettingsStore,
    ) -> Result<Value> {
        let mut pending = self.0.lock();
        let dir = root(home, id)?;
        let referenced = settings.snapshot()["providerInstances"]
            .as_object()
            .is_some_and(|m| {
                m.values().any(|e| {
                    e["driver"] == "acpRegistry"
                        && e["config"]["source"] != "local"
                        && e["config"]["agentId"]
                            .as_str()
                            .is_some_and(|s| s.trim() == id)
                })
            });
        if referenced {
            pending.remove(id);
        }
        if referenced || !dir.exists() || pending.get(id).is_some_and(|t| *t > Instant::now()) {
            return Ok(json!({"agentId":id,"removed":false}));
        }
        let fail = || unavailable("Cannot remove the managed ACP binary.");
        let real = dir.canonicalize().map_err(|_| fail())?;
        if real.parent()
            != Some(
                home.join("tools")
                    .canonicalize()
                    .map_err(|_| fail())?
                    .as_path(),
            )
        {
            return Err(denied());
        }
        let mut removed = false;
        for version in fs::read_dir(&real).map_err(|_| fail())? {
            let version = version.map_err(|_| fail())?.path();
            if !install::plain(&version, true) {
                continue;
            }
            for entry in fs::read_dir(&version).map_err(|_| fail())? {
                let path = entry.map_err(|_| fail())?.path();
                let Some((os, arch)) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.split_once('-'))
                else {
                    continue;
                };
                if !matches!(os, "linux" | "windows" | "darwin")
                    || !matches!(arch, "aarch64" | "x86_64")
                {
                    continue;
                }
                if !install::plain(&path, true) || path.canonicalize().map_err(|_| fail())? != path
                {
                    return Err(denied());
                }
                // First-party releases share the registry root but have a separate lifecycle.
                if id == "antigravity-acp"
                    && fs::symlink_metadata(path.join(".install-complete.json")).is_ok()
                {
                    continue;
                }
                fs::remove_dir_all(&path).map_err(|_| fail())?;
                removed = true;
            }
            if fs::read_dir(&version).map_err(|_| fail())?.next().is_none() {
                fs::remove_dir(version).map_err(|_| fail())?;
            }
        }
        if fs::read_dir(&real).map_err(|_| fail())?.next().is_none() {
            fs::remove_dir(real).map_err(|_| fail())?;
        }
        Ok(json!({"agentId":id,"removed":removed}))
    }
}
