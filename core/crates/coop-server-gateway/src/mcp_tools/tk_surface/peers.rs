use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_mcp::registry::sha256_hex;
use coop_server_runtime::{CommitCommandInput, ServerSecretStore};
use rusqlite::OptionalExtension;

pub(super) fn register(install: &impl Fn(&str, Value, &[&str])) {
    let id = json!({"type":"string","minLength":1});
    install("coop_environment_links", json!({}), &[]);
    install(
        "coop_environment_link",
        json!({"environmentId":id,"url":id,"hint":id,"reason":id,
        "requestedAccess":{"enum":["read-only","approval-required","auto-accept-edits","auto","full-access"]},
        "clientRequestId":{"type":"string","minLength":1,"maxLength":256}}),
        &[],
    );
    install(
        "coop_environment_unlink",
        json!({"environmentId":id}),
        &["environmentId"],
    );
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    if scope.environment_id != services.env
        || scope.authorize_tool_call(name).is_err()
        || scope.client.as_ref().is_some_and(|c| c.linked)
        || scope.is_read_only_leaf()
    {
        return Err(denied());
    }
    let shell = services.shell.as_ref().ok_or_else(denied)?;
    if name != "coop_environment_unlink"
        && services
            .dispatcher
            .settings()
            .ok_or_else(denied)?
            .snapshot()["linkedEnvironmentsEnabled"]
            != true
    {
        return Err(denied());
    }
    if name == "coop_environment_links" {
        if scope.thread.is_some() {
            services.require_live_caller_thread(scope).await?;
        }
        return list(shell, &services.env).await;
    }
    services.require_writes_environment(scope).await?;
    if name == "coop_environment_unlink" {
        let id = args["environmentId"]
            .as_str()
            .ok_or_else(denied)?
            .to_owned();
        let shell = shell.clone();
        return tokio::task::spawn_blocking(move || unlink(&shell, id))
            .await
            .map_err(|_| denied())?;
    }
    request(shell, scope, args).await
}

fn unlink(shell: &ShellStore, environment: String) -> ResultValue {
    let id = environment.clone();
    let secret=shell.sqlite().submit_write(move|db|Ok(db.query_row(
        "DELETE FROM peer_environment_links WHERE environment_id=? RETURNING secret_name",[id],|r|r.get::<_,String>(0)).optional()?))
        .map_err(|_|invalid("Could not remove the link."))?;
    if let Some(name) = &secret {
        if !name
            .strip_prefix("peer-link-")
            .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid("Invalid peer credential reference."));
        }
        ServerSecretStore::new(shell.home_dir().join("userdata/secrets"))
            .and_then(|s| s.delete(name))
            .map_err(|_| invalid("Link removed, credential cleanup failed."))?;
    }
    Ok(json!({"environmentId":environment,"removed":secret.is_some()}))
}

async fn list(shell: &ShellStore, env: &str) -> ResultValue {
    let mut links = crate::peer_rpc::list(shell).await.map_err(|_| denied())?;
    for link in &mut links {
        if let Some(fields) = link.as_object_mut() {
            for name in ["urls", "linkedAt", "lastReachedAt"] {
                fields.remove(name);
            }
        }
    }
    Ok(
        json!({"environmentId":env,"links":links,"notListed":"Use coop_environment_link to ask the user to link another machine."}),
    )
}
async fn request(shell: &ShellStore, scope: &McpInvocationScope, args: &Value) -> ResultValue {
    let caller = scope.thread.as_ref().ok_or_else(denied)?;
    let tid = &caller.thread_id;
    if args.get("url").is_some() && args.get("environmentId").is_some() {
        return Err(invalid("Choose an address or an environment ID."));
    }
    if let Some(s) = args["url"].as_str() {
        let url = reqwest::Url::parse(s).map_err(|_| invalid("Invalid address."))?;
        if !matches!(url.scheme(), "https" | "http")
            || url.path() != "/"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid("Expected a server origin without credentials."));
        }
    }
    if let Some(id) = args["environmentId"].as_str() {
        let prior=shell.sqlite().read(|db|Ok(db.query_row("SELECT label,access FROM peer_environment_links WHERE environment_id=? AND unixepoch(expires_at)>unixepoch() AND fenced=1",
            [id],|r|Ok(json!({"status":"linked","environmentId":id,"label":r.get::<_,String>(0)?,"access":r.get::<_,String>(1)?}))).optional()?)).map_err(|_|denied())?;
        if let Some(result) = prior {
            return Ok(result);
        }
    }
    let key = args["clientRequestId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| crate::random_hex(16));
    let digest = sha256_hex(&json!([tid, scope.request_namespace, key]).to_string());
    let id = format!("turn-item:link-request:{digest}");
    if args.get("clientRequestId").is_some() {
        let card = shell.turn_item(tid, &id).map_err(|_| denied())?;
        let previous = &card["item"];
        if previous["type"] == "link_request" {
            return Ok(match previous["linkStatus"].as_str() {
                Some("linked") => {
                    json!({"status":"linked","label":previous["linkedLabel"],"environmentId":previous["linkedEnvironmentId"],"access":previous["linkedAccess"]})
                }
                Some("declined" | "cancelled") => json!({"status":previous["linkStatus"]}),
                Some("failed") => json!({"status":"failed","message":previous["failure"]}),
                Some("pending") => json!({"status":"pending","turnItemId":id}),
                _ => return Err(denied()),
            });
        }
    }
    let command_id = format!("command:mcp:link-pending:{digest}");
    let (rid,node,provider,ordinal,now)=shell.sqlite().read(|db|Ok(db.query_row(
        "SELECT run_id,json_extract(payload_json,'$.rootNodeId'),json_extract(payload_json,'$.providerThreadId'),
        (SELECT coalesce(max(ordinal),0)+1 FROM orchestration_v2_projection_turn_items i WHERE i.thread_id=r.thread_id AND i.run_id=r.run_id),
        strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM orchestration_v2_projection_runs r
        WHERE thread_id=? AND status IN ('starting','preparing','running','waiting') AND coalesce(provider_instance_id,provider)=?
        ORDER BY ordinal DESC LIMIT 1",[tid,&caller.provider_instance_id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
            r.get::<_,Option<String>>(2)?,r.get::<_,i64>(3)?,r.get::<_,String>(4)?)))?)).map_err(|_|denied())?;
    let mut payload = json!({"id":id,"type":"link_request","threadId":tid,"runId":rid,"nodeId":node,"providerThreadId":provider,
        "providerTurnId":null,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"waiting",
        "title":args["url"].as_str().unwrap_or("Link an environment"),"startedAt":now,"completedAt":null,"updatedAt":now,
        "reason":args["reason"].as_str().unwrap_or_default(),"linkStatus":"pending"});
    for name in ["url", "environmentId", "hint", "requestedAccess"] {
        if let Some(v) = args.get(name) {
            payload[name] = v.clone();
        }
    }
    let event = OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{command_id}"),
            thread_id: tid.clone(),
            run_id: Some(rid),
            node_id: Some(node),
            driver: None,
            provider_instance_id: Some(caller.provider_instance_id.clone()),
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: "turn-item.updated".into(),
        payload,
    };
    shell
        .event_sink()
        .commit_command(CommitCommandInput {
            command_id,
            command_type: "provider.event".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: tid.clone(),
            occurred_at: now,
            actor_kind: "provider".into(),
            events: vec![event],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await
        .map_err(|_| invalid("Could not persist the link request."))?;
    Ok(json!({"status":"pending","turnItemId":id}))
}
