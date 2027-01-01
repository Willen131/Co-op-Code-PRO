use super::*;
use crate::LiveWsRpcDispatcher;
use std::{fs, time::Duration};

type TestResult<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

// Node resolves "acp" in the child cwd. Like agy, it also supports --version.
// All IPC uses the guarded child's stdio, with no browser, listener, or network.
const AGENT: &str = r#"
const fs = require('node:fs');
const assert = require('node:assert/strict');
const path = require('node:path');
const fixture = JSON.parse(fs.readFileSync('scenario.json'));
// This explicit executable must keep both custom and automatic profiles private.
for (const dir of ['.coop-managed-skills', 'config/skills', 'antigravity-cli/skills',
                   'config/plugins/coop-user-agents-skills/skills']) {
  assert.equal(fs.existsSync(dir), false);
}
const env = process.env;
for (const key of ['HOME','USERPROFILE','ANTIGRAVITY_PROFILE_DIR']) {
  assert.equal(path.resolve(env[key]), process.cwd());
}
for (const key of ['APPDATA','LOCALAPPDATA','XDG_CONFIG_HOME','XDG_DATA_HOME','XDG_CACHE_HOME']) {
  assert.ok(path.resolve(env[key]).startsWith(process.cwd() + path.sep));
}
for (const key of ['GOOGLE_API_KEY','GEMINI_API_KEY','COOP_HOME','NODE_OPTIONS']) {
  assert.equal(env[key], undefined);
}
const emit = frame => console.log(JSON.stringify({jsonrpc:'2.0', ...frame}));
const send = (id,result) => emit({id,result});
let pending;
require('node:readline').createInterface({input:process.stdin}).on('line', line => {
  const {id,method,params,result} = JSON.parse(line);
  fs.appendFileSync('trace', (method || result.action) + '\n');
  switch (method) {
    case 'initialize':
      assert.deepEqual(params.capabilities.elicitation, {url:{}});
      assert.deepEqual(params.clientCapabilities.elicitation, {url:{}});
      return send(id,{protocolVersion:2,authMethods:[{id:'oauth-business',type:'agent'},{id:'oauth-personal'}],
        ...(fixture.v2 ? {info:{name:'fixture'},capabilities:{}} : {agentInfo:{name:'fixture'},agentCapabilities:{}})});
    case 'auth/login':
    case 'authenticate':
      assert.equal(method,fixture.v2 ? 'auth/login' : 'authenticate');
      assert.equal(params.methodId,fixture.expected || 'oauth-personal');
      pending = id;
      return emit({id:'question',method:'elicitation/create',params:{mode:'url',elicitationId:'consent',
        url:'https://example.invalid/authorize?state=private',...fixture.prompt}});
    case undefined:
      assert.equal(id,'question');
      assert.equal(result.action,'accept');
      return send(pending,fixture.auth || {});
    case 'session/new':
      assert.equal(path.resolve(params.cwd),process.cwd());
      assert.deepEqual(params.mcpServers,[]);
      return send(id,fixture.session || {sessionId:'verified'});
    case 'auth/logout':
      if (fixture.error) return emit({id:fixture.wrongId ? id+1 : id,error:{code:fixture.error,message:'private'}});
    case 'logout':
      fs.renameSync('trace',process.cwd()+'.trace');
      fs.mkdirSync('config', {recursive:true});
      fs.writeFileSync('config/preferences.json','{}');
      return send(id,{});
    default: process.exit(2);
  }
});
"#;

fn setup(
    home: &Path,
    service: &LiveWsRpcDispatcher,
    id: &str,
    scenario: Value,
    mut config: Value,
) -> TestResult<PathBuf> {
    let node = acp_catalog::resolve("node").ok_or("Node required for the ACP fixture")?;
    config["binaryPath"] = json!(node);
    let dir =
        coop_server_runtime::provider_execution::programs::antigravity_profile(home, id, &config)
            .ok_or("missing test profile")?;
    assert!(dir.starts_with(home));
    fs::create_dir_all(&dir)?;
    // The temporary home can live under a workspace with "type": "module".
    fs::write(dir.join("package.json"), r#"{"type":"commonjs"}"#)?;
    fs::write(dir.join("acp"), AGENT)?;
    fs::write(dir.join("scenario.json"), scenario.to_string())?;
    service.settings_store().apply_request(&json!({
        "patch":{},
        "providerInstanceMutation":{
            "operation":"create","instanceId":id,
            "instance":{
                "driver":"antigravity","enabled":true,"config":config,
                "environment":[{"name":"ANTIGRAVITY_PROFILE_DIR","value":home},{"name":"GEMINI_API_KEY","value":"unrelated"}]
            }
        }
    }))?;
    Ok(dir)
}

async fn subscribe(
    service: &LiveWsRpcDispatcher,
    caller: &AuthenticatedSession,
    id: &str,
) -> TestResult<mpsc::Receiver<Value>> {
    let WsRpcOutcome::LiveStream {
        initial_chunks, rx, ..
    } = service
        .dispatch("provider.auth.subscribe", json!({"instanceId":id}), caller)
        .await?
    else {
        return Err("missing auth stream".into());
    };
    assert_eq!(initial_chunks[0]["phase"], "idle");
    assert!(initial_chunks[0]["authorizationUrl"].is_null());
    assert!(initial_chunks[0]["interaction"].is_null());
    Ok(rx)
}

async fn event(rx: &mut mpsc::Receiver<Value>, phase: &str) -> TestResult<Value> {
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = rx.recv().await {
            if matches!(msg["phase"].as_str(), Some("starting" | "verifying")) {
                continue;
            }
            assert_eq!(msg["phase"], phase, "{msg}");
            if phase != "waiting" {
                assert!(msg["authorizationUrl"].is_null());
                assert!(msg["interaction"].is_null());
            }
            return Ok(msg);
        }
        Err("auth stream closed".into())
    })
    .await?
}

fn accept(state: &Value) -> Value {
    json!({"instanceId":state["instanceId"],"flowId":state["flowId"],
        "interactionId":state["interaction"]["id"],"response":{"type":"browser","action":"accept"}})
}

#[tokio::test]
async fn antigravity_login_and_logout_publish_both_protocols() -> TestResult {
    let (home, service, mut caller) = fixture()?;
    caller.scopes.push("providers:manage".into());
    for v2 in [false, true] {
        let (id, cfg, scenario) = if v2 {
            (
                "enterprise",
                json!({"homePath":home.0.join("custom"),"authMethod":"oauth-business"}),
                json!({"v2":true,"expected":"oauth-business","error":-32601}),
            )
        } else {
            ("personal", json!({}), json!({}))
        };
        let dir = setup(&home.0, &service, id, scenario, cfg)?;
        let mut rx = subscribe(&service, &caller, id).await?;
        let WsRpcOutcome::LiveStream { rx: mut config, .. } = service
            .dispatch("subscribeServerConfig", json!({}), &caller)
            .await?
        else {
            return Err("missing provider stream".into());
        };
        for action in ["provider.auth.start", "provider.auth.logout"] {
            let WsRpcOutcome::Unary(start) = service
                .dispatch(action, json!({"instanceId":id}), &caller)
                .await?
            else {
                return Err("missing flow".into());
            };
            if action == "provider.auth.start" {
                let waiting = event(&mut rx, "waiting").await?;
                assert_eq!(waiting["interaction"]["requiresConsent"], true);
                assert_eq!(waiting["interaction"]["url"], waiting["authorizationUrl"]);
                assert_eq!(waiting["flowId"], start["flowId"]);
                service
                    .dispatch("provider.auth.respond", accept(&waiting), &caller)
                    .await?;
            }
            let done = event(&mut rx, "succeeded").await?;
            assert_eq!(done["flowId"], start["flowId"]);
            let update = tokio::time::timeout(Duration::from_secs(15), config.recv())
                .await?
                .ok_or("missing status")?;
            assert_eq!(update["type"], "providerStatuses");
            let provider = update["payload"]["providers"]
                .as_array()
                .ok_or("providers")?
                .iter()
                .find(|p| p["instanceId"] == id && p["driver"] == "antigravity")
                .ok_or("missing updated provider")?;
            assert!(provider["version"].is_string());
            assert_eq!(
                provider["auth"]["status"],
                if action == "provider.auth.start" {
                    "authenticated"
                } else {
                    "unauthenticated"
                }
            );
            assert!(!update.to_string().contains("state=private"));
        }
        assert!(dir.join("config/preferences.json").is_file());
        let trace = fs::read_to_string(dir.with_extension("trace"))?;
        assert_eq!(
            trace,
            if v2 {
                "initialize\nauth/login\naccept\nsession/new\ninitialize\nauth/logout\nlogout\n"
            } else {
                "initialize\nauthenticate\naccept\nsession/new\ninitialize\nauth/logout\n"
            }
        );
    }
    Ok(())
}

#[tokio::test]
async fn antigravity_consent_and_cancellation_are_bound_to_session_instance_and_flow() -> TestResult
{
    let (home, service, mut caller) = fixture()?;
    caller.scopes.push("providers:manage".into());
    let mut other = caller.clone();
    other.session_id = "different".into();
    let a = setup(&home.0, &service, "one", json!({}), json!({}))?;
    let b = setup(&home.0, &service, "two", json!({}), json!({}))?;
    assert_ne!(a, b);
    let mut first = subscribe(&service, &caller, "one").await?;
    let mut observer = subscribe(&service, &other, "one").await?;
    let mut second = subscribe(&service, &other, "two").await?;
    for (id, owner) in [("one", &caller), ("two", &other)] {
        service
            .dispatch("provider.auth.start", json!({"instanceId":id}), owner)
            .await?;
    }
    let waiting = event(&mut first, "waiting").await?;
    let concurrent = event(&mut second, "waiting").await?;
    event(&mut observer, "idle").await?;
    let _redacted = subscribe(&service, &other, "one").await?;
    let cancel = json!({"instanceId":"one","flowId":waiting["flowId"]});
    let mut stale = accept(&waiting);
    stale["flowId"] = concurrent["flowId"].clone();
    let mut unrelated = accept(&waiting);
    unrelated["interactionId"] = json!("other");
    for (method, input, session) in [
        ("provider.auth.respond", accept(&waiting), &other),
        ("provider.auth.cancel", cancel.clone(), &other),
        ("provider.auth.respond", stale, &caller),
        ("provider.auth.respond", unrelated, &caller),
        ("provider.auth.start", json!({"instanceId":"one"}), &caller),
        (
            "server.acceptAcpRegistryUrlAuth",
            json!({"instanceId":"one","elicitationId":"consent"}),
            &caller,
        ),
    ] {
        assert!(
            service.dispatch(method, input, session).await.is_err(),
            "{method}"
        );
    }
    service
        .dispatch("provider.auth.cancel", cancel, &caller)
        .await?;
    event(&mut first, "cancelled").await?;
    assert!(
        service
            .dispatch("provider.auth.respond", accept(&waiting), &caller)
            .await
            .is_err()
    );
    service
        .dispatch("provider.auth.respond", accept(&concurrent), &other)
        .await?;
    event(&mut second, "succeeded").await?;
    assert_eq!(
        fs::read_to_string(a.join("trace"))?,
        "initialize\nauthenticate\n"
    );
    assert!(fs::read_to_string(b.join("trace"))?.ends_with("accept\nsession/new\n"));
    Ok(())
}

#[tokio::test]
async fn antigravity_rejects_invalid_prompts_sessions_and_unrelated_errors() -> TestResult {
    let (home, service, mut caller) = fixture()?;
    caller.scopes.push("providers:manage".into());
    for (id, scenario, last) in [
        (
            "insecure",
            json!({"prompt":{"url":"http://example.invalid/auth"}}),
            "authenticate",
        ),
        (
            "credentials",
            json!({"prompt":{"url":"https://name:pass@example.invalid/"}}),
            "authenticate",
        ),
        (
            "foreign",
            json!({"prompt":{"sessionId":"other"}}),
            "authenticate",
        ),
        (
            "invalid",
            json!({"session":{"sessionId":" "}}),
            "session/new",
        ),
        (
            "negative",
            json!({"auth":{"authenticated":false}}),
            "accept",
        ),
        ("failure", json!({"error":-32000}), "auth/logout"),
        (
            "mismatch",
            json!({"v2":true,"error":-32601,"wrongId":true}),
            "auth/logout",
        ),
    ] {
        let dir = setup(&home.0, &service, id, scenario, json!({}))?;
        let mut rx = subscribe(&service, &caller, id).await?;
        let action = if last == "auth/logout" {
            "provider.auth.logout"
        } else {
            "provider.auth.start"
        };
        service
            .dispatch(action, json!({"instanceId":id}), &caller)
            .await?;
        if matches!(last, "session/new" | "accept") {
            let waiting = event(&mut rx, "waiting").await?;
            service
                .dispatch("provider.auth.respond", accept(&waiting), &caller)
                .await?;
        }
        let failed = event(&mut rx, "failed").await?;
        assert!(!failed.to_string().contains("private"));
        assert_eq!(
            fs::read_to_string(dir.join("trace"))?.lines().last(),
            Some(last)
        );
    }
    Ok(())
}
