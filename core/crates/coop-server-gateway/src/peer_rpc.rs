use crate::{
    AuthenticatedSession, GatewayError, WsRpcOutcome, ws_rpc_settings::SettingsStore,
    ws_rpc_shell_store::ShellStore,
};
use coop_contracts::{EventBase, OrchestrationDomainEvent};
use coop_server_runtime::CommitCommandInput;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::sync::Arc;
mod oauth;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, GatewayError>;
fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn fail() -> GatewayError {
    GatewayError::Internal {
        reason: "Peer link storage failed.".into(),
    }
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.trim() == *s)
        .ok_or_else(|| bad("Invalid peer link input."))
}
pub(crate) fn supports(method: &str) -> bool {
    matches!(method, "peerLinks.list" | "peerLinks.answerRequest")
}
pub(crate) async fn dispatch(
    method: &str,
    payload: Value,
    session: &AuthenticatedSession,
    shell: &Arc<ShellStore>,
    settings: &Arc<SettingsStore>,
    env: &str,
) -> Result<WsRpcOutcome> {
    crate::check_rpc_permission(method, session)?;
    if session.is_mobile_access || session.is_mcp_client {
        return Err(GatewayError::Forbidden {
            reason: "Peer links require a local client.".into(),
        });
    }
    match method {
        "peerLinks.list" => Ok(WsRpcOutcome::Unary(json!({"links":list(shell).await?}))),
        "peerLinks.answerRequest" => {
            answer(shell, settings, env, payload).await?;
            Ok(WsRpcOutcome::UnaryVoid)
        }
        _ => Err(GatewayError::UnknownMethod {
            method: method.into(),
        }),
    }
}

pub(crate) async fn list(shell: &ShellStore) -> Result<Vec<Value>> {
    let rows=shell.sqlite().read(|db|{
        let mut stmt=db.prepare("SELECT environment_id,label,access,CASE WHEN fenced=1 THEN expires_at ELSE linked_at END,last_error,urls_json,
            fenced<>1 OR coalesce(unixepoch(expires_at)<=unixepoch(),1),linked_at,last_reached_at
            FROM peer_environment_links ORDER BY linked_at,environment_id")?;
        Ok(stmt.query_map([],|r|Ok((json!({"environmentId":r.get::<_,String>(0)?,"label":r.get::<_,String>(1)?,
            "access":r.get::<_,String>(2)?,"expiresAt":r.get::<_,String>(3)?,"lastError":r.get::<_,Option<String>>(4)?,
            "linkedAt":r.get::<_,String>(7)?,"lastReachedAt":r.get::<_,Option<String>>(8)?}),
            r.get::<_,String>(5)?,r.get::<_,bool>(6)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).map_err(|_|fail())?;
    let client = oauth::client(2)?;
    let mut links = Vec::new();
    for (mut link, origins, expired) in rows {
        let urls: Vec<String> = serde_json::from_str(&origins).map_err(|_| fail())?;
        link["urls"] = json!(urls);
        link["status"] = json!(if expired { "expired" } else { "unreachable" });
        if !expired {
            let id = field(&link, "environmentId")?;
            let mut pending = futures_util::stream::FuturesUnordered::new();
            for url in &urls {
                pending.push(oauth::describe(&client, url));
            }
            use futures_util::StreamExt;
            let mut label = None;
            while let Some(answer) = pending.next().await {
                if let Some(answer) = answer
                    && answer["environmentId"] == id
                    && answer["label"].is_string()
                {
                    label = Some(answer["label"].clone());
                    break;
                }
            }
            drop(pending);
            if let Some(label) = label {
                link["status"] = json!("reachable");
                link["label"] = label;
            }
        }
        links.push(link);
    }
    Ok(links)
}

async fn answer(
    shell: &ShellStore,
    settings: &SettingsStore,
    env: &str,
    payload: Value,
) -> Result<()> {
    let tid = field(&payload, "threadId")?;
    let key = field(&payload, "turnItemId")?;
    let answer = &payload["answer"];
    let _lock = ANSWER_LOCK.lock().await;
    let mut card = shell.turn_item(tid, key)?["item"].clone();
    if card["type"] != "link_request" || card["linkStatus"] != "pending" || card["threadId"] != tid
    {
        return Err(bad("No pending link request."));
    }
    let run = field(&card, "runId")?.to_owned();
    let node = field(&card, "nodeId")?.to_owned();
    let result = match field(answer, "type")? {
        "decline" => Ok(None),
        "link" if settings.snapshot()["linkedEnvironmentsEnabled"] != true => {
            Err(bad("Linked environments are disabled."))
        }
        "link"
            if card.get("url").is_some()
                && card.get("environmentId").is_some()
                && answer.get("environmentId").is_some() =>
        {
            Err(bad("Request an updated link card."))
        }
        "link" => oauth::connect(shell, env, answer).await.map(Some),
        "use-existing" => {
            let id = field(answer, "environmentId")?;
            shell.sqlite().read(|db|Ok(db.query_row("SELECT label,access FROM peer_environment_links WHERE environment_id=? AND fenced=1 AND unixepoch(expires_at)>unixepoch()",
                [id],|r|Ok(json!({"environmentId":id,"label":r.get::<_,String>(0)?,"access":r.get::<_,String>(1)?}))).optional()?))
                .map_err(|_|fail())?.ok_or_else(||bad("This machine is no longer linked.")).map(Some)
        }
        _ => return Err(bad("Invalid peer link answer.")),
    };
    let (state, status) = match result {
        Ok(None) => ("declined", "cancelled"),
        Ok(Some(link)) => {
            card["linkedEnvironmentId"] = link["environmentId"].clone();
            card["linkedLabel"] = link["label"].clone();
            card["linkedAccess"] = link["access"].clone();
            ("linked", "completed")
        }
        Err(_) => {
            card["failure"] = json!(
                "Could not establish the peer link. Check the machine, access and pairing code."
            );
            ("failed", "failed")
        }
    };
    if shell.turn_item(tid, key)?["item"]["linkStatus"] != "pending" {
        return Err(bad("Link request already closed."));
    }
    let now = crate::auth_schema::format_unix_secs_rfc3339(crate::unix_now_secs());
    card["status"] = json!(status);
    card["linkStatus"] = json!(state);
    card["updatedAt"] = json!(now);
    card["completedAt"] = json!(now);
    let command_id = format!("link-request:{key}:{state}");
    let event = OrchestrationDomainEvent {
        base: EventBase {
            id: format!("evt:{command_id}"),
            thread_id: tid.into(),
            run_id: Some(run),
            node_id: Some(node),
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: now.clone(),
        },
        event_type: "turn-item.updated".into(),
        payload: card,
    };
    shell
        .event_sink()
        .commit_command(CommitCommandInput {
            command_id,
            command_type: "link_request.record".into(),
            aggregate_kind: "thread".into(),
            aggregate_id: tid.into(),
            occurred_at: now,
            actor_kind: "user".into(),
            events: vec![event],
            effects: vec![],
            cancel_outbox: None,
            barrier_threads: vec![],
        })
        .await
        .map_err(|_| fail())?;
    Ok(())
}

static ANSWER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
