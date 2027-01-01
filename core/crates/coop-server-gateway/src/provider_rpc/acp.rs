//! Short-lived, isolated ACP management connections. No prompts or workspace tool grants.
use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use coop_process_guard::{GuardedChild, SpawnSpec};
use rusqlite::OptionalExtension;
use std::{ffi::OsString, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

mod antigravity;

fn fail() -> GatewayError {
    unavailable("ACP agent management request failed.")
}
pub(super) fn url(s: &str) -> bool {
    s.len() <= 2048
        && reqwest::Url::parse(s).is_ok_and(|u| {
            matches!(u.scheme(), "http" | "https")
                && u.username().is_empty()
                && u.password().is_none()
        })
}
fn bounded(s: &Value, n: usize) -> Option<&str> {
    s.as_str()
        .filter(|s| !s.is_empty() && s.trim() == *s && s.chars().count() <= n)
}

pub(super) struct Agent {
    _child: GuardedChild,
    input: tokio::process::ChildStdin,
    output: BufReader<tokio::process::ChildStdout>,
    next: u32,
    pub(super) capabilities: Value,
    pub(super) auth: Value,
    pub(super) v2: bool,
}
impl Agent {
    pub(super) async fn logout(&mut self) -> Result<()> {
        // Some V1 agents implement auth/logout without advertising a capability.
        self.request("auth/logout", json!({})).await?;
        for _ in 0..128 {
            let msg = self.frame().await?;
            if msg.get("id").is_none() && msg["error"].is_null() {
                continue;
            }
            let result = if msg["id"] == self.next
                && msg.get("method").is_none()
                && msg.get("result").is_none()
                && msg["error"]["code"] == -32601
            {
                self.call("logout", json!({})).await?
            } else {
                self.result(msg)?
            };
            if result == false
                || result["success"] == false
                || result["authenticated"] == true
                || result["loggedOut"] == false
                || !result["error"].is_null()
            {
                return Err(fail());
            }
            return Ok(());
        }
        Err(fail())
    }

    pub(super) async fn open(home: &Path, entry: &Value, cwd: &Path, auth: bool) -> Result<Self> {
        if entry["driver"] != "acpRegistry" || entry["enabled"] == false {
            return Err(denied());
        }
        let config = &entry["config"];
        let (program, arguments) = if config["source"] == "local" {
            let file = acp_catalog::resolve(field(config, "commandPath")?).ok_or_else(fail)?;
            (file, config["commandArgs"].clone())
        } else {
            let (file, binary, _) = acp_catalog::installed(home, field(config, "agentId")?)?;
            (file, binary["args"].clone())
        };
        if !program.is_absolute()
            || !cwd.is_absolute()
            || !cwd.is_dir()
            || cfg!(windows)
                && !program
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        {
            return Err(denied());
        }
        let args = arguments
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| v.as_str().map(OsString::from).ok_or_else(fail))
            .collect::<Result<Vec<_>>>()?;
        let mut envs = Self::platform_env();
        for key in ["USERPROFILE", "HOME", "LOCALAPPDATA", "APPDATA"] {
            if let Some(value) = std::env::var_os(key) {
                envs.push((key.into(), value));
            }
        }
        for item in entry["environment"].as_array().into_iter().flatten() {
            if item["sensitive"] == true
                || item["valueRedacted"] == true
                || item["secret"].is_object()
            {
                return Err(unavailable(
                    "ACP environment requires protected credentials.",
                ));
            }
            let key = field(item, "name")?;
            let value = item["value"].as_str().ok_or_else(fail)?;
            envs.push((key.into(), value.into()));
        }
        Self::connect(program, args, cwd, envs, auth).await
    }

    fn platform_env() -> Vec<(OsString, OsString)> {
        [
            "PATH",
            "SystemRoot",
            "ComSpec",
            "TEMP",
            "TMP",
            "PATHEXT",
            "WINDIR",
            "LANG",
            "LC_ALL",
        ]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|v| (OsString::from(key), v)))
        .collect()
    }

    async fn connect(
        program: PathBuf,
        args: Vec<OsString>,
        cwd: &Path,
        envs: Vec<(OsString, OsString)>,
        auth: bool,
    ) -> Result<Self> {
        let mut child = GuardedChild::spawn(SpawnSpec {
            program,
            args,
            cwd: Some(cwd.into()),
            env_clear: true,
            envs,
            kill_on_parent_death: true,
            hide_window: true,
            extra_pipes: 0,
        })
        .map_err(|_| fail())?;
        let input = child.take_stdin().ok_or_else(fail)?;
        let output = BufReader::new(child.take_stdout().ok_or_else(fail)?);
        let mut stderr = child.take_stderr().ok_or_else(fail)?;
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        });
        let mut agent = Self {
            _child: child,
            input,
            output,
            next: 0,
            capabilities: Value::Null,
            auth: Value::Null,
            v2: false,
        };
        let info = json!({"name":"coop-code","version":env!("CARGO_PKG_VERSION")});
        let caps = if auth {
            json!({"elicitation":{"url":{}}})
        } else {
            json!({})
        };
        let init=agent.call("initialize",json!({"protocolVersion":2,"clientInfo":info,"info":info,"capabilities":caps,"clientCapabilities":caps})).await?;
        agent.v2 = init["info"].is_object();
        agent.capabilities = init[if agent.v2 {
            "capabilities"
        } else {
            "agentCapabilities"
        }]
        .clone();
        agent.auth = init["authMethods"].clone();
        Ok(agent)
    }
    pub(super) async fn send(&mut self, msg: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&msg).map_err(|_| fail())?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await.map_err(|_| fail())
    }
    pub(super) async fn request(&mut self, method: &str, params: Value) -> Result<()> {
        self.next += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params}))
            .await
    }
    async fn frame(&mut self) -> Result<Value> {
        let mut line = vec![];
        let n = (&mut self.output)
            .take(2 * 1024 * 1024)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| fail())?;
        if n == 0 || line.last() != Some(&b'\n') {
            return Err(fail());
        }
        let value: Value = serde_json::from_slice(&line).map_err(|_| fail())?;
        if value["jsonrpc"] != "2.0" {
            return Err(fail());
        }
        Ok(value)
    }
    pub(super) async fn read(&mut self) -> Result<Value> {
        let value = self.frame().await?;
        if !value["error"].is_null() {
            return Err(fail());
        }
        Ok(value)
    }
    pub(super) fn result(&self, msg: Value) -> Result<Value> {
        if msg["id"] != self.next
            || msg.get("method").is_some()
            || msg.get("result").is_none()
            || !msg["error"].is_null()
        {
            return Err(fail());
        }
        Ok(msg["result"].clone())
    }
    pub(super) async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.request(method, params).await?;
        for _ in 0..128 {
            let value = self.read().await?;
            if value.get("id").is_none() {
                continue;
            }
            return self.result(value);
        }
        Err(fail())
    }
}

fn project(shell: &ShellStore, input: &Value) -> Result<PathBuf> {
    let id = field(input, "projectId")?;
    shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT workspace_root FROM projection_projects
        WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL",
                [id],
                |r| r.get::<_, String>(0),
            )?)
        })
        .map(PathBuf::from)
        .map_err(|_| denied())
}

pub(super) fn owner(shell: &ShellStore, instance: &str, sid: &str) -> Result<Option<String>> {
    shell.sqlite().read(|db|Ok(db.query_row("SELECT p.thread_id FROM orchestration_v2_projection_provider_threads p
        JOIN orchestration_v2_projection_threads t ON p.thread_id=t.thread_id WHERE p.driver='acpRegistry'
        AND p.provider_instance_id=?1 AND json_extract(p.payload_json,'$.nativeThreadRef.nativeId')=?2
        AND t.deleted_at IS NULL ORDER BY t.updated_at DESC LIMIT 1",(instance,sid),|r|r.get::<_,String>(0)).optional()?)).map_err(|_|fail())
}
fn providers(rows: &Value) -> Result<Value> {
    let data=rows["providers"].as_array().ok_or_else(fail)?.iter().take(64).filter_map(|row|{
        let id=bounded(&row["providerId"],256)?;
        let supported=row["supported"].as_array()?.iter().filter_map(|v|bounded(v,64)).take(16).collect::<Vec<_>>();
        let current=&row["current"];
        let config=bounded(&current["apiType"],64).zip(current["baseUrl"].as_str().filter(|s|url(s)))
            .map(|(api,base)|json!({"apiType":api,"baseUrl":base}));
        Some(json!({"providerId":id,"supported":supported,"required":row["required"].as_bool()?,"current":config}))
    }).collect::<Vec<_>>();
    Ok(json!({"providers":data}))
}

async fn configure(agent: &mut Agent, method: &str, input: &Value) -> Result<Value> {
    if !agent.capabilities["providers"].is_object() {
        return Err(unavailable(
            "Agent does not support provider configuration.",
        ));
    }
    let data = providers(&agent.call("providers/list", json!({})).await?)?;
    if method == "server.listAcpRegistryProviders" {
        return Ok(data);
    }
    let id = field(input, "providerId")?;
    let row = data["providers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|v| v["providerId"] == id))
        .ok_or_else(denied)?;
    if method == "server.disableAcpRegistryProvider" {
        if row["required"] != false {
            return Err(denied());
        }
        agent
            .call("providers/disable", json!({"providerId":id}))
            .await?;
        return Ok(json!({"disabled":true}));
    }
    if !row["supported"]
        .as_array()
        .is_some_and(|a| a.contains(&input["apiType"]))
        || !url(field(input, "baseUrl")?)
    {
        return Err(bad("Invalid provider protocol or URL."));
    }
    let mut request =
        json!({"providerId":id,"apiType":input["apiType"],"baseUrl":input["baseUrl"]});
    if let Some(headers) = input.get("headers") {
        let fields = headers.as_object().ok_or_else(denied)?;
        if fields.len() > 32
            || fields.iter().any(|(k, v)| {
                k.len() > 128
                    || k.trim() != k
                    || k.is_empty()
                    || k.contains(['\n', '\r'])
                    || v.as_str()
                        .is_none_or(|s| s.len() > 8192 || s.contains(['\n', '\r']))
            })
        {
            return Err(bad("Invalid provider headers."));
        }
        request["headers"] = headers.clone();
    }
    agent.call("providers/set", request).await?;
    Ok(json!({"configured":true}))
}

async fn sessions(
    agent: &mut Agent,
    shell: &ShellStore,
    cwd: &Path,
    id: &str,
    input: &Value,
    delete: bool,
) -> Result<Value> {
    let caps = agent.capabilities["sessionCapabilities"].clone();
    if delete {
        let sid = bounded(&input["sessionId"], 1024).ok_or_else(denied)?;
        if !caps["delete"].is_object() || owner(shell, id, sid)?.is_some() {
            return Err(denied());
        }
        agent
            .call("session/delete", json!({"sessionId":sid}))
            .await?;
        return Ok(json!({"deleted":true}));
    }
    if !caps["list"].is_object() {
        return Err(unavailable("Session listing is unavailable."));
    }
    let mut params = json!({"cwd":cwd});
    if let Some(cursor) = input.get("cursor") {
        params["cursor"] = json!(bounded(cursor, 2048).ok_or_else(denied)?);
    }
    let response = agent.call("session/list", params).await?;
    let mut sessions = vec![];
    for s in response["sessions"]
        .as_array()
        .ok_or_else(fail)?
        .iter()
        .take(256)
    {
        let Some(sid) = bounded(&s["sessionId"], 1024) else {
            continue;
        };
        let Some(dir) = bounded(&s["cwd"], 4096) else {
            continue;
        };
        let dirs = s["additionalDirectories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| bounded(d, 4096))
            .take(32)
            .collect::<Vec<_>>();
        sessions.push(json!({"sessionId":sid,"cwd":dir,"additionalDirectories":dirs,"title":bounded(&s["title"],1024),
            "updatedAt":bounded(&s["updatedAt"],128),"importedThreadId":owner(shell,id,sid)?}));
    }
    Ok(
        json!({"sessions":sessions,"nextCursor":bounded(&response["nextCursor"],2048),"canLoad":agent.capabilities["loadSession"]==true,
        "canResume":caps["resume"].is_object(),"canDelete":caps["delete"].is_object()}),
    )
}

pub(super) async fn dispatch(
    service: &ProviderRpc,
    shell: &Arc<ShellStore>,
    method: &str,
    input: &Value,
) -> Result<Value> {
    let id = field(input, "instanceId")?;
    let settings = service.settings.snapshot();
    let entry = &settings["providerInstances"][id];
    let logout = method == "server.logoutAcpRegistry";
    let cwd = if logout {
        service.home.clone()
    } else {
        project(shell, input)?
    };
    tokio::time::timeout(Duration::from_secs(30),async{
        let _guard=service.acp_gate.lock().await;
        let mut agent=Agent::open(&service.home,entry,&cwd,false).await?;
        if method=="server.importAcpRegistrySession"{
            return acp_import::import(shell,&mut agent,input,&cwd,&settings).await;
        }
        if matches!(method,"server.listAcpRegistrySessions"|"server.deleteAcpRegistrySession"){
            return sessions(&mut agent,shell,&cwd,id,input,method=="server.deleteAcpRegistrySession").await;
        }
        let result=if logout{
            if !agent.capabilities["auth"]["logout"].is_object(){return Err(denied());}
            agent.logout().await?;
            json!({"loggedOut":true})
        }else{configure(&mut agent,method,input).await?};
        if method!="server.listAcpRegistryProviders"{
            let _=service.config.send(json!({"version":1,"type":"providerStatuses","payload":snapshot(&service.home,&service.settings)}));
        }
        Ok(result)
    }).await.map_err(|_|fail())?
}
