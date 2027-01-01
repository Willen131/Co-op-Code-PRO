use super::*;
use crate::settings_secrets::provider_auth_slot;
use coop_server_runtime::ServerSecretStore;

pub(super) fn adopt(
    home: &Path,
    id: &str,
    shell: &crate::ws_rpc_shell_store::ShellStore,
    transfer: &Value,
) -> Result<()> {
    if crate::provider_hydration::has_managed_profile(
        &home
            .join("userdata/providers/codex")
            .join(id)
            .join("shadow"),
    ) {
        return Err(bad("Sign out of the CLI profile before changing accounts."));
    }
    let active=shell.sqlite().read(|db|Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE coalesce(provider_instance_id,provider)=?
        AND status IN ('starting','preparing','running','waiting','awaiting_approval'))",[id],|r|r.get::<_,bool>(0))?)).map_err(|_|denied())?;
    if active {
        return Err(bad(
            "Stop active provider sessions before changing accounts.",
        ));
    }
    let mut dir = home.to_owned();
    for name in ["userdata", "secrets"] {
        dir.push(name);
        if !dir.exists() {
            std::fs::create_dir(&dir).map_err(|_| denied())?;
        }
        if !install::plain(&dir, true) {
            return Err(denied());
        }
    }
    let store = ServerSecretStore::new(dir).map_err(|_| denied())?;
    let client = field(&transfer["registration"], "clientId")?;
    let subject = field(&transfer["credentials"], "subject")?;
    let registrations = provider_auth_slot("codex-chatgpt-registration", id);
    let credentials = provider_auth_slot("codex-chatgpt", id);
    let before = read(&store, &registrations)?;
    let sessions = read(&store, &credentials)?;
    let update = |saved: Option<&Value>, key: &str, mut next: Value| -> Result<Vec<Value>> {
        let mut items = match saved {
            None => vec![],
            Some(v) if v.get(key).is_some() => v[key].as_array().ok_or_else(denied)?.clone(),
            Some(v) => vec![v.clone()],
        };
        for prior in &items {
            if field(prior, "clientId")? == client {
                if prior.get("subject").is_some_and(|v| v != subject) {
                    return Err(denied());
                }
                if key == "profiles"
                    && next.get("connectionLabel").is_none()
                    && prior["connectionLabel"].is_string()
                {
                    next["connectionLabel"] = prior["connectionLabel"].clone();
                }
            }
        }
        items.retain(|prior| prior["clientId"] != client);
        items.insert(0, next);
        Ok(items)
    };
    let mut r = transfer["registration"].clone();
    r.as_object_mut().ok_or_else(denied)?.retain(|key, _| {
        matches!(
            key.as_str(),
            "clientId" | "subject" | "email" | "redirectUri" | "connectionLabel" | "sharingEnabled"
        )
    });
    let mut c = transfer["credentials"].clone();
    c.as_object_mut().ok_or_else(denied)?.retain(|key, _| {
        matches!(
            key.as_str(),
            "clientId"
                | "subject"
                | "email"
                | "accessToken"
                | "refreshToken"
                | "idToken"
                | "issuer"
                | "expiresAt"
                | "earliestRefreshAt"
                | "scopes"
        )
    });
    let records = update(before.as_ref(), "profiles", r)?;
    let tokens = update(sessions.as_ref(), "sessions", c)?;
    let encode = |v: Value| {
        serde_json::to_vec(&v)
            .ok()
            .filter(|bytes| bytes.len() <= 1024 * 1024)
            .ok_or_else(denied)
    };
    let registry = encode(json!({"profiles":records,"lastClientId":client}))?;
    let data = encode(json!({"sessions":tokens,"activeClientId":client}))?;
    store.set(&registrations, &registry).map_err(|_| denied())?;
    if store.set(&credentials, &data).is_err() {
        if let Some(old) = before {
            store
                .set(&registrations, &encode(old)?)
                .map_err(|_| denied())?;
        } else {
            store.delete(&registrations).map_err(|_| denied())?;
        }
        return Err(denied());
    }
    Ok(())
}

pub(super) fn reset(home: &Path, input: &Value) -> Result<Value> {
    let iid = field(input, "instanceId")?;
    let model = input
        .get("modelId")
        .map(|_| field(input, "modelId").map(str::to_lowercase))
        .transpose()?;
    let dir = home.join("caches");
    let path = dir.join("contextWindowCalibration.json");
    if !path.exists() {
        return Ok(json!({"clearedCount":0}));
    }
    if !install::plain(&dir, true) || !install::plain(&path, false) {
        return Err(denied());
    }
    let fail = || unavailable("Calibration cache unavailable.");
    let mut envelope: Value =
        serde_json::from_slice(&std::fs::read(&path).map_err(|_| fail())?).map_err(|_| fail())?;
    if envelope["version"] != 1 {
        return Err(fail());
    }
    let entries = envelope["entries"].as_array_mut().ok_or_else(fail)?;
    let before = entries.len();
    entries.retain(|row| {
        row["instanceId"] != iid
            || model.as_ref().is_some_and(|m| {
                row["modelId"]
                    .as_str()
                    .is_none_or(|s| s.trim().to_lowercase() != *m)
            })
    });
    let count = before - entries.len();
    if count > 0 {
        crate::settings_secrets::persist_json_atomic_safe(&path, &envelope)?;
    }
    Ok(json!({"clearedCount":count}))
}

pub(super) fn reconnect(home: &Path, id: &str, method: &str) -> Result<Value> {
    if method == "chatgpt-change-account" {
        return Ok(Value::Null);
    }
    let dir = home.join("userdata/secrets");
    let requested = method.strip_prefix("chatgpt-profile:");
    if !dir.exists() && requested.is_none() {
        return Ok(Value::Null);
    }
    if !install::plain(&home.join("userdata"), true) || !install::plain(&dir, true) {
        return Err(denied());
    }
    let store = ServerSecretStore::new(dir).map_err(|_| denied())?;
    let saved = read(
        &store,
        &provider_auth_slot("codex-chatgpt-registration", id),
    )?
    .unwrap_or(Value::Null);
    let sessions = read(&store, &provider_auth_slot("codex-chatgpt", id))?.unwrap_or(Value::Null);
    let active = requested
        .or_else(|| sessions["activeClientId"].as_str())
        .or_else(|| sessions["clientId"].as_str())
        .or_else(|| saved["lastClientId"].as_str())
        .or_else(|| saved["clientId"].as_str())
        .map(str::to_owned);
    let find = |value: Value, key: &str| {
        value[key]
            .as_array()
            .map_or_else(|| vec![value.clone()], Vec::clone)
            .into_iter()
            .find(|v| v["clientId"].is_string() && v["clientId"].as_str() == active.as_deref())
    };
    let Some(mut profile) = find(saved, "profiles") else {
        return if requested.is_some() {
            Err(bad("Connection unavailable."))
        } else {
            Ok(Value::Null)
        };
    };
    profile.as_object_mut().ok_or_else(denied)?.retain(|k, _| {
        matches!(
            k.as_str(),
            "clientId" | "subject" | "email" | "redirectUri" | "connectionLabel" | "sharingEnabled"
        )
    });
    if let Some(session) = find(sessions, "sessions")
        && session["idToken"].is_string()
    {
        profile["idTokenHint"] = session["idToken"].clone();
    }
    Ok(profile)
}

fn read(store: &ServerSecretStore, key: &str) -> Result<Option<Value>> {
    let path = store.secret_path(key).map_err(|_| denied())?;
    if path.exists()
        && (!install::plain(&path, false) || !path.metadata().is_ok_and(|m| m.len() <= 1024 * 1024))
    {
        return Err(denied());
    }
    store
        .get(key)
        .map_err(|_| denied())?
        .map(|v| serde_json::from_slice(v.expose_secret()).map_err(|_| denied()))
        .transpose()
}

pub(super) fn active_session(home: &Path, id: &str, clear: bool) -> Result<Option<Value>> {
    let dir = home.join("userdata/secrets");
    if !dir.exists() {
        return Ok(None);
    }
    if !install::plain(&home.join("userdata"), true) || !install::plain(&dir, true) {
        return Err(denied());
    }
    let store = ServerSecretStore::new(dir).map_err(|_| denied())?;
    let slot = provider_auth_slot("codex-chatgpt", id);
    let Some(value) = read(&store, &slot)? else {
        return Ok(None);
    };
    let mut sessions = if let Some(items) = value.get("sessions") {
        items.as_array().ok_or_else(denied)?.clone()
    } else {
        vec![value.clone()]
    };
    let active = if value.get("sessions").is_some() {
        &value["activeClientId"]
    } else {
        &value["clientId"]
    };
    if active.is_null() {
        return Ok(None);
    }
    let index = sessions
        .iter()
        .position(|s| s["clientId"] == *active)
        .ok_or_else(denied)?;
    let selected = sessions.remove(index);
    if clear {
        if sessions.is_empty() {
            store.delete(&slot).map_err(|_| denied())?;
        } else {
            let updated = json!({"activeClientId":null,"sessions":sessions});
            store
                .set(&slot, &serde_json::to_vec(&updated).map_err(|_| denied())?)
                .map_err(|_| denied())?;
        }
    }
    Ok(Some(selected))
}

pub(super) fn remove(home: &Path, id: &str, method: &str) -> Result<Value> {
    let client = method
        .strip_prefix("chatgpt-profile:")
        .filter(|c| c.starts_with("oaiapp_"))
        .ok_or_else(denied)?;
    let dir = home.join("userdata/secrets");
    if !install::plain(&home.join("userdata"), true) || !install::plain(&dir, true) {
        return Err(denied());
    }
    let store = ServerSecretStore::new(dir).map_err(|_| denied())?;
    let slot = provider_auth_slot("codex-chatgpt-registration", id);
    let mut saved = read(&store, &slot)?.ok_or_else(denied)?;
    if saved.get("profiles").is_none() {
        saved = json!({"profiles":[saved],"lastClientId":saved["clientId"]});
    }
    let mut profiles = saved["profiles"].as_array().ok_or_else(denied)?.clone();
    if profiles.iter().any(|p| {
        !p["clientId"]
            .as_str()
            .is_some_and(|s| s.starts_with("oaiapp_"))
    }) {
        return Err(denied());
    }
    let mut matched = profiles.iter().filter(|p| p["clientId"] == client);
    let profile = matched.next().ok_or_else(denied)?;
    if matched.next().is_some() || profile.get("subject").is_some() {
        return Err(denied());
    }
    let mut active = Vec::new();
    if let Some(sessions) = read(&store, &provider_auth_slot("codex-chatgpt", id))? {
        match sessions.get("sessions") {
            Some(items) => {
                for session in items.as_array().ok_or_else(denied)? {
                    active.push(field(session, "clientId")?.to_owned());
                }
            }
            None => active.push(field(&sessions, "clientId")?.to_owned()),
        }
        if sessions["activeClientId"] == client || active.iter().any(|c| c == client) {
            return Err(denied());
        }
    }
    profiles.retain(|p| p["clientId"] != client);
    if saved["lastClientId"] == client {
        saved["lastClientId"] = profiles
            .first()
            .map(|p| p["clientId"].clone())
            .unwrap_or(Value::Null);
    }
    let methods=profiles.iter().take(30).map(|p|{
        let client=p["clientId"].as_str().unwrap_or_default();
        json!({"id":format!("chatgpt-profile:{client}"),"type":"agent","name":p["connectionLabel"].as_str().filter(|s|!s.is_empty()).unwrap_or("ChatGPT account"),
            "description":null,"canRemove":p.get("subject").is_none()&&!active.iter().any(|s|s==client)})
    }).collect::<Vec<_>>();
    saved["profiles"] = Value::Array(profiles);
    store
        .set(&slot, &serde_json::to_vec(&saved).map_err(|_| denied())?)
        .map_err(|_| unavailable("Could not remove registration."))?;
    Ok(
        json!({"instanceId":id,"phase":"idle","flowId":null,"authorizationUrl":null,"expiresAt":null,"message":null,
        "interaction":null,"credentialOwner":"coop","methods":methods}),
    )
}
