use super::*;
use coop_process_guard::{GuardedChild, SpawnSpec};
use rand::{RngCore, rngs::OsRng};
use std::{ffi::OsString, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

fn key() -> String {
    let mut b = [0u8; 16];
    OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 15) | 0x40;
    b[8] = (b[8] & 63) | 0x80;
    let h = format!("{:032x}", u128::from_be_bytes(b));
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

fn unavailable_credit() -> GatewayError {
    unavailable("Codex could not redeem the reset credit.")
}

struct Client {
    _process: GuardedChild,
    input: tokio::process::ChildStdin,
    output: BufReader<tokio::process::ChildStdout>,
}

impl Client {
    fn open(program: PathBuf, args: Vec<OsString>, profile: &Path) -> Result<Self> {
        let mut envs: Vec<_> = [
            "PATH",
            "SystemRoot",
            "TEMP",
            "TMP",
            "WINDIR",
            "PATHEXT",
            "USERPROFILE",
            "HOME",
            "LOCALAPPDATA",
            "APPDATA",
        ]
        .into_iter()
        .filter_map(|k| std::env::var_os(k).map(|v| (OsString::from(k), v)))
        .collect();
        envs.push(("CODEX_HOME".into(), profile.as_os_str().into()));
        let mut process = GuardedChild::spawn(SpawnSpec {
            program,
            args,
            cwd: Some(profile.into()),
            env_clear: true,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .map_err(|_| unavailable_credit())?;
        let input = process.take_stdin().ok_or_else(unavailable_credit)?;
        let output = BufReader::new(process.take_stdout().ok_or_else(unavailable_credit)?);
        let mut err = process.take_stderr().ok_or_else(unavailable_credit)?;
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
        });
        Ok(Self {
            _process: process,
            input,
            output,
        })
    }
    async fn send(&mut self, v: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&v).map_err(|_| unavailable_credit())?;
        bytes.push(b'\n');
        self.input
            .write_all(&bytes)
            .await
            .map_err(|_| unavailable_credit())
    }
    async fn call(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        for _ in 0..128 {
            let mut line = vec![];
            (&mut self.output)
                .take(2 * 1024 * 1024)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| unavailable_credit())?;
            if line.last() != Some(&b'\n') {
                return Err(unavailable_credit());
            }
            let v: Value = serde_json::from_slice(&line).map_err(|_| unavailable_credit())?;
            if v.get("id").is_none() {
                continue;
            }
            if v["id"] != id
                || !v["error"].is_null()
                || !v["result"].is_object()
                || v.get("method").is_some()
            {
                return Err(unavailable_credit());
            }
            return Ok(v["result"].clone());
        }
        Err(unavailable_credit())
    }
    async fn consume(&mut self, pending: &mut Option<String>) -> Result<Value> {
        let k = pending.get_or_insert_with(key);
        let response=tokio::time::timeout(Duration::from_secs(20),async {
            self.call(1,"initialize",json!({"clientInfo":{"name":"coop-code","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}})).await?;
            self.send(json!({"method":"initialized","params":{}})).await?;
            self.call(2,"account/rateLimitResetCredit/consume",json!({"idempotencyKey":k})).await
        }).await.map_err(|_|unavailable_credit())??;
        let outcome = response["outcome"]
            .as_str()
            .filter(|s| {
                matches!(
                    *s,
                    "reset" | "noCredit" | "alreadyRedeemed" | "nothingToReset"
                )
            })
            .ok_or_else(unavailable_credit)?;
        *pending = None;
        let mut result = json!({"outcome":outcome});
        let refresh = tokio::time::timeout(
            Duration::from_secs(5),
            self.call(3, "account/rateLimits/read", json!({})),
        )
        .await;
        if outcome == "reset"
            && !matches!(refresh,Ok(Ok(ref limits)) if limits["rateLimits"].is_object())
        {
            result["warning"] = json!("Reset applied. Refresh to confirm the new limits.");
        }
        Ok(result)
    }
}

// Only the local driver banks credits. Never fall through to an ambient host account.
pub(super) async fn redeem(service: &ProviderRpc, input: &Value) -> Result<Value> {
    let id = field(input, "instanceId")?;
    let settings = service.settings.snapshot();
    let entry = &settings["providerInstances"][id];
    let config = &entry["config"];
    if input.get("sourceId").is_some()
        || entry["enabled"] != true
        || entry["driver"] != "codex"
        || config["setupMode"] == "managed"
        || entry["environment"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    {
        return Err(denied());
    }
    let profile = PathBuf::from(field(config, "homePath")?);
    if !profile.is_absolute()
        || !install::plain(&profile, true)
        || !crate::provider_hydration::has_managed_profile(&profile)
    {
        return Err(denied());
    }
    let profile = profile.canonicalize().map_err(|_| denied())?;
    let program = match config["binaryPath"].as_str() {
        Some(path) if !path.is_empty() && path != "codex" => PathBuf::from(path),
        _ => std::env::var_os("COOP_CODE_CODEX_BIN")
            .map(PathBuf::from)
            .ok_or_else(unavailable_credit)?,
    };
    if !program.is_absolute()
        || !install::plain(&program, false)
        || cfg!(windows)
            && !program
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Err(denied());
    }
    let lock = service
        .redemption
        .lock()
        .entry(profile.clone())
        .or_default()
        .clone();
    let mut pending = lock.lock().await;
    Client::open(program, vec!["app-server".into()], &profile)?
        .consume(&mut pending)
        .await
}

#[cfg(test)]
#[tokio::test]
async fn unknown_outcomes_keep_the_key_until_a_definite_redemption()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let (home, _, _) = super::tests::fixture()?;
    let (runner, args): (std::path::PathBuf, Vec<std::ffi::OsString>) =
        if let Some(node) = acp_catalog::resolve("node") {
            let script = home.0.join("app.cjs");
            std::fs::write(
                &script,
                r#"
const fs=require("node:fs");
require("node:readline").createInterface({input:process.stdin}).on("line",line=>{
const {id,method,params}=JSON.parse(line);
const reply=result=>console.log(JSON.stringify({id,result}));
if(method==="initialize")return reply({});
if(method==="initialized")return;
if(method==="account/rateLimitResetCredit/consume"){
 const key=params.idempotencyKey;
 if(!/^[a-f0-9-]{14}4[a-f0-9-]{4}[89ab][a-f0-9-]{16}$/.test(key))return process.exit(2);
 if(!fs.existsSync("pending")){fs.writeFileSync("pending",key);return process.exit(1);}
 if(fs.readFileSync("pending","utf8")!==key)return process.exit(2);
 return reply({outcome:"reset"});
}
if(method==="account/rateLimits/read")return reply({rateLimits:{primary:{usedPercent:0}}});
process.exit(2);
});
"#,
            )?;
            (node, vec![script.into()])
        } else {
            let py = acp_catalog::resolve("python3").ok_or("node or python3 required")?;
            let script = home.0.join("app.py");
            std::fs::write(
                &script,
                r#"
import json, os, re, sys
for line in sys.stdin:
    msg = json.loads(line)
    mid, method, params = msg.get("id"), msg.get("method"), msg.get("params") or {}
    if method == "initialize":
        print(json.dumps({"id": mid, "result": {}}), flush=True)
    elif method == "initialized":
        continue
    elif method == "account/rateLimitResetCredit/consume":
        key = params.get("idempotencyKey", "")
        if not re.match(r"^[a-f0-9-]{14}4[a-f0-9-]{4}[89ab][a-f0-9-]{16}$", key):
            sys.exit(2)
        if not os.path.exists("pending"):
            open("pending", "w", encoding="utf-8").write(key)
            sys.exit(1)
        if open("pending", "r", encoding="utf-8").read() != key:
            sys.exit(2)
        print(json.dumps({"id": mid, "result": {"outcome": "reset"}}), flush=True)
    elif method == "account/rateLimits/read":
        print(json.dumps({"id": mid, "result": {"rateLimits": {"primary": {"usedPercent": 0}}}}), flush=True)
    else:
        sys.exit(2)
"#,
            )?;
            (py, vec!["-u".into(), script.into()])
        };
    let open = || Client::open(runner.clone(), args.clone(), &home.0);
    let mut pending = None;
    assert!(open()?.consume(&mut pending).await.is_err());
    assert!(pending.is_some());
    assert_eq!(
        open()?.consume(&mut pending).await?,
        json!({"outcome":"reset"})
    );
    assert!(pending.is_none());
    Ok(())
}
