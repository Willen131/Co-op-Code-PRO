use super::*;

pub(super) fn method_id<'a>(input: &'a Value, config: &'a Value) -> Result<&'a str> {
    let id = if input.get("methodId").is_some() {
        field(input, "methodId")?
    } else {
        ["authMethod", "authMethodId"]
            .into_iter()
            .filter_map(|key| config[key].as_str().map(str::trim))
            .find(|id| !id.is_empty())
            .unwrap_or("oauth-personal")
    };
    if id.len() > 128 || id.chars().any(char::is_control) {
        return Err(denied());
    }
    Ok(id)
}

pub(super) async fn run(
    flow: &Flow,
    home: &Path,
    instance: &str,
    entry: &Value,
    selected: Option<&str>,
    logout: bool,
) -> Result<()> {
    let antigravity = entry["driver"].as_str().unwrap_or(instance) == "antigravity";
    let (mut agent, cwd) = if antigravity {
        acp::Agent::antigravity(home, instance, &entry["config"]).await?
    } else {
        (
            acp::Agent::open(home, entry, home, true).await?,
            home.to_owned(),
        )
    };
    if logout {
        if !antigravity && !agent.capabilities["auth"]["logout"].is_object() {
            return Err(denied());
        }
        agent.logout().await?;
        if antigravity {
            crate::provider_hydration::record_antigravity_auth(home, instance, &cwd, false)?;
        }
        return Ok(());
    }
    let id = agent
        .auth
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["type"].is_null() || v["type"] == "agent")
        .filter_map(|v| v["id"].as_str())
        .find(|s| selected.is_none_or(|wanted| wanted == *s))
        .ok_or_else(denied)?;
    let params = json!({"methodId": id});
    agent
        .request(
            if agent.v2 {
                "auth/login"
            } else {
                "authenticate"
            },
            params,
        )
        .await?;
    loop {
        let msg = agent.read().await?;
        if msg.get("id").is_none() {
            continue;
        }
        if msg["method"] != "elicitation/create" {
            let result = agent.result(msg)?;
            if antigravity && (result["authenticated"] == false || rejected(&result)) {
                return Err(denied());
            }
            break;
        }
        consent(flow, &mut agent, &msg, antigravity).await?;
    }
    verifying(flow);
    let result = agent
        .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await?;
    let sid = field(&result, "sessionId")?;
    if antigravity && (rejected(&result) || sid.len() > 1024 || sid.chars().any(char::is_control)) {
        return Err(denied());
    }
    if antigravity {
        crate::provider_hydration::record_antigravity_auth(home, instance, &cwd, true)?;
    }
    Ok(())
}

fn rejected(result: &Value) -> bool {
    result == false || result["success"] == false || !result["error"].is_null()
}

fn verifying(flow: &Flow) {
    flow.state.send_modify(|v| {
        v["phase"] = json!("verifying");
        v["authorizationUrl"] = Value::Null;
        v["interaction"] = Value::Null;
    });
}

fn secure_url(link: &str) -> bool {
    link.len() <= 16384
        && link
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
        && !link.contains(['\\', '\n', '\r', '\t'])
        && reqwest::Url::parse(link).is_ok_and(|u| {
            u.scheme() == "https"
                && u.host().is_some()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

async fn consent(
    flow: &Flow,
    agent: &mut acp::Agent,
    msg: &Value,
    antigravity: bool,
) -> Result<()> {
    let params = &msg["params"];
    let link = field(params, "url")?;
    let key = field(params, "elicitationId")?;
    // Authentication precedes session/new. A session-scoped prompt cannot belong
    // to this management connection.
    let valid = if antigravity {
        params["sessionId"].is_null()
            && (msg["id"].is_string() || msg["id"].is_i64() || msg["id"].is_u64())
            && !key.chars().any(char::is_control)
            && secure_url(link)
    } else {
        acp::url(link)
    };
    if params["mode"] != "url" || key.len() > 128 || !valid {
        return Err(denied());
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    *flow.consent.lock() = Some((key.into(), tx));
    flow.state.send_modify(|v| {
        v["phase"] = json!("waiting");
        v["authorizationUrl"] = json!(link);
        v["interaction"] = json!({"type":"browser","requiresConsent":true,"id":key,"url":link});
    });
    let accepted = rx.await.unwrap_or(false);
    if antigravity {
        verifying(flow);
    }
    let action = if accepted { "accept" } else { "decline" };
    agent
        .send(json!({"jsonrpc":"2.0","id":msg["id"],"result":{"action":action}}))
        .await?;
    if !accepted {
        return Err(denied());
    }
    Ok(())
}
