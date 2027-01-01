use super::*;
use rand::{Rng, RngCore, rngs::OsRng};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};

pub(crate) struct Pending {
    pub(crate) target: String,
    pub(crate) state: String,
    pub(crate) send: oneshot::Sender<Url>,
}
pub(crate) type Slot = Mutex<Option<Pending>>;

pub(crate) fn complete(slot: &Slot, raw: &str) -> Result<()> {
    let mut guard = slot.lock();
    let pending = guard.as_ref().ok_or_else(denied)?;
    let url = callback(raw, &pending.target, &pending.state)?;
    guard
        .take()
        .ok_or_else(denied)?
        .send
        .send(url)
        .map_err(|_| denied())
}

fn random<const N: usize>() -> String {
    let mut v = [0u8; N];
    OsRng.fill_bytes(&mut v);
    B64.encode(v)
}

const MAX_CALLBACK_HEADERS: usize = 20 * 1024;

async fn read_callback_headers(socket: &mut (impl tokio::io::AsyncRead + Unpin)) -> Result<Vec<u8>> {
    const END: &[u8] = b"\r\n\r\n";
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    while bytes.len() < MAX_CALLBACK_HEADERS {
        let limit = chunk.len().min(MAX_CALLBACK_HEADERS - bytes.len());
        let n = socket.read(&mut chunk[..limit]).await.map_err(|_| denied())?;
        if n == 0 {
            break;
        }
        // A terminator can straddle reads. Only its unfinished prefix needs rescanning.
        let start = bytes.len().saturating_sub(END.len() - 1);
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(offset) = bytes[start..].windows(END.len()).position(|s| s == END) {
            bytes.truncate(start + offset + END.len());
            return Ok(bytes);
        }
    }
    Err(denied())
}

async fn receive(server: TcpListener, target: &str, state: &str) -> Result<Url> {
    loop {
        let (mut socket, peer) = server.accept().await.map_err(|_| denied())?;
        if !peer.ip().is_loopback() {
            continue;
        }
        let request = tokio::time::timeout(Duration::from_secs(3), async {
            let bytes = read_callback_headers(&mut socket).await?;
            let line = std::str::from_utf8(&bytes)
                .map_err(|_| denied())?
                .lines()
                .next()
                .ok_or_else(denied)?;
            let query = line
                .strip_prefix("GET /auth/callback?")
                .and_then(|s| s.strip_suffix(" HTTP/1.1"))
                .ok_or_else(denied)?;
            callback(&format!("{target}?{query}"), target, state)
        })
        .await;
        let accepted = matches!(request, Ok(Ok(_)));
        let status = if accepted {
            "200 OK"
        } else {
            "400 Bad Request"
        };
        let msg = if accepted {
            "Response received. Return to Co-op Code to check sign-in."
        } else {
            "Invalid sign-in response."
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{msg}",
            msg.len()
        );
        let _ = socket.write_all(reply.as_bytes()).await;
        if let Ok(Ok(url)) = request {
            return Ok(url);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn callback_header_terminator_can_span_reads() -> Result<()> {
    let headers: &[u8] = b"GET / HTTP/1.1\r\n\r\n";
    for split in headers.len() - 3..headers.len() {
        let (mut prefix, suffix) = headers.split_at(split);
        let mut stream = prefix.chain(suffix);
        assert_eq!(read_callback_headers(&mut stream).await?, headers);
        assert!(read_callback_headers(&mut prefix).await.is_err());
    }
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn callback_requires_complete_headers_within_the_limit()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let target = format!("http://{address}/auth/callback");
    let request = format!(
        "GET /auth/callback?code=fixture&state=synthetic HTTP/1.1\r\nHost: {address}\r\nX-Pad: "
    );
    let server = receive(listener, &target, "synthetic");
    let client = async {
        for (suffix, expected) in [("\r\n\r", "400"), ("\r\n\r\n", "200")] {
            let mut stream = tokio::net::TcpStream::connect(address).await?;
            let mut bytes = request.as_bytes().to_vec();
            bytes.resize(MAX_CALLBACK_HEADERS - suffix.len(), b'a');
            bytes.extend_from_slice(suffix.as_bytes());
            stream.write_all(&bytes).await?;
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await?;
            assert!(reply.starts_with(&format!("HTTP/1.1 {expected} ")));
        }
        Ok::<_, std::io::Error>(())
    };
    let (result, sent) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server, client)
    })
    .await?;
    sent?;
    result?;
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn stray_loopback_request_does_not_cancel_the_callback()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let target = format!("http://{}/auth/callback", listener.local_addr()?);
    let base = target.clone();
    let task = tokio::spawn(async move { receive(listener, &base, "synthetic").await });
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    for (state, status) in [("stale", 400), ("synthetic", 200)] {
        let reply = client
            .get(format!("{target}?code=fixture&state={state}"))
            .send()
            .await?;
        assert_eq!(reply.status().as_u16(), status);
        assert!(!reply.text().await?.contains("fixture"));
    }
    assert!(
        task.await??
            .query_pairs()
            .any(|(k, v)| k == "state" && v == "synthetic")
    );
    Ok(())
}

pub(crate) async fn sign_in(
    environment: &str,
    profile: &Value,
    manual: bool,
    slot: Option<&Slot>,
    publish: impl Fn(Option<&str>),
) -> Result<Value> {
    if !profile.is_null() {
        registration(profile)?;
    }
    let discovery = Discovery::open().await?;
    let listener = if manual {
        None
    } else {
        Some(
            TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|_| unavailable("Cannot start local sign-in callback."))?,
        )
    };
    let port = match &listener {
        Some(s) => s.local_addr().map_err(|_| denied())?.port(),
        None => OsRng.gen_range(49152u16..=65535u16),
    };
    let target = format!("http://127.0.0.1:{port}/auth/callback");
    let state = random::<32>();
    let nonce = random::<32>();
    let verifier = random::<64>();
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let saved = profile["clientId"].as_str().filter(|_| {
        !profile["redirectUri"]
            .as_str()
            .is_some_and(|s| s.starts_with("http://localhost:"))
    });
    let mut request = discovery.authorize.clone();
    request.set_query(None);
    {
        let mut q = request.query_pairs_mut();
        q.append_pair("client_id", saved.unwrap_or("dynamic_agent_client"))
            .append_pair("ext_agent_host_id", &format!("urn:uuid:{environment}"))
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", &target)
            .append_pair(
                "scope",
                "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
            )
            .append_pair("resource", RESOURCE)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &challenge);
        if saved.is_none() {
            q.append_pair("agent_name_hint", "Co-op Code");
        } else {
            for (key, name) in [("email", "login_hint"), ("idTokenHint", "id_token_hint")] {
                if let Some(v) = profile[key].as_str() {
                    q.append_pair(name, v);
                }
            }
            if profile["sharingEnabled"] == false {
                q.append_pair("prompt", "consent");
            }
        }
    }
    if request.as_str().len() > 16384 {
        return Err(denied());
    }
    let (send, rx) = oneshot::channel();
    if let Some(slot) = slot {
        *slot.lock() = Some(Pending {
            target: target.clone(),
            state: state.clone(),
            send,
        });
    }
    publish(Some(request.as_str()));
    let browser = async {
        match listener {
            Some(s) => receive(s, &target, &state).await,
            None => std::future::pending().await,
        }
    };
    let response = tokio::select! {
        biased;
        response=rx,if slot.is_some()=>response.map_err(|_|denied())?,
        response=browser=>response?,
    };
    if let Some(slot) = slot {
        slot.lock().take();
    }
    publish(None);
    let query = |key: &str| {
        response
            .query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let code = query("code").ok_or_else(denied)?;
    let returned = query("client_id");
    if saved.is_some() && returned.is_some() && returned.as_deref() != saved {
        return Err(denied());
    }
    let client = saved
        .or(returned.as_deref())
        .filter(|s| client_id(s))
        .ok_or_else(denied)?;
    let tokens = fetch(discovery.client.post(discovery.token.clone()).form(&[
        ("grant_type", "authorization_code"),
        ("client_id", client),
        ("code", &code),
        ("code_verifier", &verifier),
        ("redirect_uri", &target),
        ("resource", RESOURCE),
    ]))
    .await?;
    if !field(&tokens, "token_type")?.eq_ignore_ascii_case("bearer") {
        return Err(denied());
    }
    let lifetime = tokens["expires_in"]
        .as_i64()
        .filter(|s| *s > 0)
        .and_then(|s| s.checked_mul(1000))
        .ok_or_else(denied)?;
    let scopes: Vec<_> = field(&tokens, "scope")?.split_whitespace().collect();
    if !scopes.contains(&SCOPE) {
        return Err(denied());
    }
    let keys = discovery.keys().await?;
    let now = now_ms();
    let claims = verify(field(&tokens, "id_token")?, client, &keys, now / 1000)?;
    if claims["nonce"] != nonce
        || saved.is_some() && profile.get("subject").is_some_and(|s| s != &claims["sub"])
    {
        return Err(denied());
    }
    let profile = json!({
        "registration":{"clientId":client,"subject":claims["sub"],"email":claims["email"],"redirectUri":target,"sharingEnabled":true},
        "credentials":{"clientId":client,"subject":claims["sub"],"email":claims["email"],"issuer":ISSUER,"accessToken":tokens["access_token"],
            "idToken":tokens["id_token"],"refreshToken":tokens["refresh_token"],"expiresAt":now.checked_add(lifetime).ok_or_else(denied)?,
            "earliestRefreshAt":tokens["earliest_refresh_at"].as_f64().map(|n|n*1000.0),"scopes":scopes}
    });
    precheck(&profile, now)?;
    Ok(profile)
}

pub(crate) fn interaction(state: &mut Value, url: Option<&str>, manual: bool) {
    state["phase"] = json!(if url.is_some() {
        "waiting"
    } else {
        "verifying"
    });
    state["authorizationUrl"] = json!(url);
    state["interaction"]=url.map_or(Value::Null,|s|json!({"type":"browser","requiresConsent":false,"acceptsCallback":manual,"url":s,"id":state["flowId"]}));
}

pub(crate) fn handoff(input: &Value) -> Result<WsRpcOutcome> {
    let id = field(input, "instanceId")?;
    let environment = field(input, "environmentId")?.to_owned();
    if environment.len() > 128
        || field(input, "attemptId")?.len() > 128
        || input["returnUrl"].as_str().is_none_or(|s| s.len() > 4096)
        || input.get("profile").is_none()
    {
        return Err(denied());
    }
    let profile = input["profile"].clone();
    if !profile.is_null() {
        registration(&profile)?;
    }
    let mut initial = json!({"instanceId":id,"flowId":crate::random_hex(16),"phase":"starting","interaction":null,"credentialOwner":"coop","message":null,"expiresAt":null,"authorizationUrl":null});
    let initial_chunks = vec![json!({"phase":"auth","state":initial})];
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let auth = sign_in(&environment, &profile, false, None, |url| {
            let mut state = initial.clone();
            interaction(&mut state, url, false);
            let _ = tx.try_send(json!({"phase":"auth","state":state}));
        });
        let result = tokio::select! {
            _=tx.closed()=>return,
            value=tokio::time::timeout(Duration::from_secs(600),auth)=>value,
        };
        let packet = if let Ok(Ok(verified)) = result {
            json!({"phase":"finished","profile":verified})
        } else {
            initial["phase"] = json!("failed");
            initial["message"] = json!("ChatGPT sign-in failed.");
            json!({"phase":"auth","state":initial})
        };
        let _ = tx.send(packet).await;
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks,
        rx,
        is_terminal: false,
    })
}
