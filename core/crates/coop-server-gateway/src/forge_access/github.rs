use super::*;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const SLOT: &str = "source-control-Z2l0aHVi-c2lnbklucw-Z2l0aHViLmNvbQ";

pub(super) struct Pending {
    owner: String,
    code: String,
    interval: Duration,
    deadline: Instant,
    cancelled: CancellationToken,
    polling: Mutex<()>,
}

fn reason(msg: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: format!("GitHub device sign-in {msg}"),
    }
}
fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn start(service: &ForgeAccess, owner: &str, client_id: &str) -> Output {
    let mut slot = service.pending.lock().await;
    if slot
        .as_ref()
        .is_some_and(|v| v.owner != owner && v.deadline > Instant::now())
    {
        return Err(reason("already active"));
    }
    let request = service
        .http()?
        .post(format!("{}/login/device/code", service.urls.login))
        .json(&json!({"client_id":client_id}));
    let data = response(request).await?;
    let code = text(&data, "device_code")?.to_owned();
    let user_code = text(&data, "user_code")?;
    let url = text(&data, "verification_uri")?;
    if url.trim_end_matches('/') != "https://github.com/login/device" {
        return Err(failed());
    }
    let ttl = data["expires_in"]
        .as_u64()
        .filter(|n| (1..=3600).contains(n))
        .ok_or_else(failed)?;
    let interval = data["interval"].as_u64().unwrap_or(5).clamp(1, ttl);
    let pending = Pending {
        owner: owner.into(),
        code,
        interval: Duration::from_secs(interval),
        deadline: Instant::now() + Duration::from_secs(ttl),
        cancelled: CancellationToken::new(),
        polling: Mutex::default(),
    };
    if let Some(old) = slot.replace(Arc::new(pending)) {
        old.cancelled.cancel();
    }
    Ok(json!({"userCode":user_code,"verificationUri":url,"expiresAt":unix_ms()+ttl*1000}))
}

async fn poll(
    service: &ForgeAccess,
    pending: &Pending,
    client_id: &str,
) -> Result<(String, Value)> {
    let mut interval = pending.interval;
    loop {
        tokio::time::sleep(interval).await;
        let data=response(service.http()?.post(format!("{}/login/oauth/access_token",service.urls.login)).json(&json!({
            "client_id":client_id,"device_code":pending.code,"grant_type":"urn:ietf:params:oauth:grant-type:device_code"
        }))).await?;
        match data["error"].as_str() {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval += Duration::from_secs(5);
                continue;
            }
            Some("expired_token") => return Err(reason("expired")),
            Some("access_denied") => return Err(reason("denied")),
            Some(_) => return Err(failed()),
            None => {}
        }
        let token = text(&data, "access_token")?;
        let viewer = response(
            service
                .http()?
                .get(format!("{}/user", service.urls.api))
                .bearer_auth(token),
        )
        .await?;
        let account = text(&viewer, "login")?.to_owned();
        let mut secret = json!({"accessToken":token,"account":account});
        if let Some(ttl) = data["expires_in"].as_u64() {
            secret["expiresAt"] = json!(unix_ms().saturating_add(ttl.saturating_mul(1000)));
        }
        return Ok((account, secret));
    }
}

async fn wait(
    service: &ForgeAccess,
    owner: &str,
    client_id: &str,
    settings: &SettingsStore,
) -> Output {
    let pending = service
        .pending
        .lock()
        .await
        .as_ref()
        .filter(|v| v.owner == owner)
        .cloned()
        .ok_or_else(|| reason("not started"))?;
    let _guard = pending
        .polling
        .try_lock()
        .map_err(|_| reason("already waiting"))?;
    let result = tokio::select! {
        _=pending.cancelled.cancelled()=>return Err(reason("cancelled")),
        _=tokio::time::sleep_until(pending.deadline)=>Err(reason("expired")),
        result=poll(service,&pending,client_id)=>result
    };
    let mut slot = service.pending.lock().await;
    if !slot.as_ref().is_some_and(|v| Arc::ptr_eq(v, &pending)) {
        return Err(reason("cancelled"));
    }
    slot.take();
    let (account, session) = result?;
    let current = settings.snapshot();
    let github = &current["sourceControlHosts"]["github"];
    let mut signins = github["signIns"].as_object().cloned().unwrap_or_default();
    let mut hosts = github["hosts"].as_object().cloned().unwrap_or_default();
    signins.insert("github.com".into(), json!(session.to_string()));
    hosts.insert(
        "github.com".into(),
        json!({"account":account,"enabled":true}),
    );
    settings
        .apply_patch(&json!({"sourceControlHosts":{"github":{"signIns":signins,"hosts":hosts}}}))
        .map_err(|_| failed())?;
    Ok(json!({"account":account}))
}

async fn covered(service: &ForgeAccess, token: &str, repository: &str) -> Result<bool> {
    let (owner, name) = repository.split_once('/').ok_or_else(invalid)?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return Err(invalid());
    }
    let request = |path: &str| -> Result<RequestBuilder> {
        Ok(service
            .http()?
            .get(format!("{}/user/installations{path}", service.urls.api))
            .bearer_auth(token))
    };
    for page in 1..=20 {
        let data = response(request(&format!("?per_page=100&page={page}"))?).await?;
        let installs = data["installations"].as_array().ok_or_else(failed)?;
        for install in installs {
            if !install["account"]["login"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(owner))
            {
                continue;
            }
            if install["repository_selection"] == "all" {
                return Ok(true);
            }
            let id = install["id"].as_u64().ok_or_else(failed)?;
            for offset in 1..=20 {
                let repos = response(request(&format!(
                    "/{id}/repositories?per_page=100&page={offset}"
                ))?)
                .await?;
                let repos = repos["repositories"].as_array().ok_or_else(failed)?;
                if repos.iter().any(|v| {
                    v["full_name"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(repository))
                }) {
                    return Ok(true);
                }
                if repos.len() < 100 {
                    break;
                }
                if offset == 20 {
                    return Err(failed());
                }
            }
        }
        if installs.len() < 100 {
            return Ok(false);
        }
    }
    Err(failed())
}

pub(super) async fn execute(
    service: &ForgeAccess,
    method: &str,
    p: &Value,
    owner: &str,
    store: &ServerSecretStore,
    settings: &SettingsStore,
) -> Output {
    let host = text(p, "host")?;
    let provider = text(p, "provider")?;
    let client_id = service
        .urls
        .client_id
        .as_deref()
        .filter(|_| provider == "github" && host.eq_ignore_ascii_case("github.com"));
    if method == "sourceControl.appAccess" {
        let repository = text(p, "repository")?;
        let signed_out = json!({"status":"signed-out"});
        if client_id.is_none()
            || settings.snapshot()["sourceControlHosts"]["github"]["hosts"]["github.com"]["enabled"]
                == false
        {
            return Ok(signed_out);
        }
        let Some(value) = store.get(SLOT).map_err(|_| failed())? else {
            return Ok(signed_out);
        };
        let secret: Value = serde_json::from_slice(value.expose_secret()).map_err(|_| failed())?;
        if secret["expiresAt"]
            .as_u64()
            .is_some_and(|deadline| deadline <= unix_ms())
        {
            return Ok(signed_out);
        }
        let access = covered(service, text(&secret, "accessToken")?, repository).await?;
        return Ok(json!({"status":if access{"covered"}else{"not-covered"}}));
    }
    let client_id = client_id.ok_or_else(|| reason("unsupported or not configured"))?;
    match method {
        "sourceControl.signInStart" => start(service, owner, client_id).await,
        "sourceControl.signInWait" => wait(service, owner, client_id, settings).await,
        "sourceControl.signInCancel" => {
            let mut slot = service.pending.lock().await;
            if slot.as_ref().is_some_and(|v| v.owner != owner) {
                return Err(reason("not started"));
            }
            if let Some(old) = slot.take() {
                old.cancelled.cancel();
            }
            Ok(Value::Null)
        }
        _ => Err(invalid()),
    }
}
