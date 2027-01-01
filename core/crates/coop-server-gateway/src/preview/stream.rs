use super::*;
use axum::{
    body::Body,
    extract::{FromRequest, Multipart, Request, ws::CloseFrame},
    http::header,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};

fn target(state: &GatewayState, q: &Params) -> Option<Arc<Tab>> {
    state
        .ws_rpc
        .dispatcher
        .settings()?
        .preview
        .find(q.get("threadId")?, q.get("tabId")?)
        .filter(|t| t.desktop.is_none())
}

pub(crate) async fn upload(
    State(state): State<Arc<GatewayState>>,
    Query(q): Query<Params>,
    req: Request,
) -> Response {
    let mut access = match authenticate_preview(
        &state,
        req.headers(),
        &q,
        "POST",
        "/api/preview-stream/upload",
        "preview:operate",
    ) {
        Ok(access) => access,
        Err(e) => return e,
    };
    let (Some(tab), Some(id)) = (target(&state, &q), q.get("chooser")) else {
        return StatusCode::CONFLICT.into_response();
    };
    let mut multipart = match Multipart::from_request(req, &state).await {
        Ok(m) => m,
        Err(e) => return e.into_response(),
    };
    let mut files = vec![];
    let mut count = 0;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return e.into_response(),
        };
        count += 1;
        if count > 20 {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        }
        let Some(name) = field.file_name() else {
            continue;
        };
        let name = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_owned();
        if name.is_empty() || name.chars().any(char::is_control) {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let mime = field
            .content_type()
            .unwrap_or("application/octet-stream")
            .to_owned();
        let bytes = match field.bytes().await {
            Ok(b) => b,
            Err(e) => return e.into_response(),
        };
        files.push(json!({"name":name,"mimeType":mime,"buffer":STANDARD.encode(bytes)}));
    }
    if !access.active() || access.session.expires_at <= unix_now_secs() {
        return StatusCode::FORBIDDEN.into_response();
    }
    match tab.request("upload", json!({"id":id,"files":files})).await {
        Ok(Value::Bool(true)) => StatusCode::NO_CONTENT,
        Ok(_) => StatusCode::CONFLICT,
        Err(_) => StatusCode::BAD_GATEWAY,
    }
    .into_response()
}

pub(crate) async fn stream(
    State(state): State<Arc<GatewayState>>,
    Query(q): Query<Params>,
    req: Request,
) -> Response {
    let path = req.uri().path();
    if path != "/api/preview-stream/download" && path != "/api/preview-stream/ws" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let access =
        match authenticate_preview(&state, req.headers(), &q, "GET", path, "orchestration:read") {
            Ok(s) => s,
            Err(e) => return e,
        };
    let tab = target(&state, &q);
    if path.ends_with("/download") {
        let (Some(tab), Some(id)) = (tab, q.get("id")) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(data) = tab.request("download", json!({"id":id})).await else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let Some(path) = data["path"].as_str() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(file) = tokio::fs::File::open(path).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let name = data["fileName"]
            .as_str()
            .unwrap_or("download")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        return (
            [
                (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}\""),
                ),
                (header::CACHE_CONTROL, "private, no-store".to_owned()),
            ],
            Body::from_stream(
                tokio_util::io::ReaderStream::new(file).take_until(invalidated(access)),
            ),
        )
            .into_response();
    }
    if ["threadId", "tabId"]
        .iter()
        .any(|k| q.get(*k).is_none_or(String::is_empty))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(ws) = WebSocketUpgrade::from_request(req, &state).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let can_operate = access.session.has_scope("preview:operate")
        && q.get("interactive").is_none_or(|v| v != "false");
    let number = |k: &str, default: u32, max: u32| {
        q.get(k)
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default)
            .min(max)
    };
    let opts = json!({"quality":number("quality",70,100),"maxWidth":number("maxWidth",1280,7680),"maxHeight":number("maxHeight",800,4320)});
    ws.max_message_size(256 * 1024)
        .on_upgrade(move |mut socket| async move {
            let Some(tab) = tab else {
                close(&mut socket, 4404, "tab closed").await;
                return;
            };
            let Ok(_viewer) = tab.viewer.clone().try_acquire_owned() else {
                close(&mut socket, 1013, "viewer busy").await;
                return;
            };
            struct Viewer<'a>(&'a Tab);
            impl Drop for Viewer<'_> {
                fn drop(&mut self) {
                    self.0.stop_stream();
                }
            }
            let _stop_before_release = Viewer(&tab);
            let session_id = access.session.session_id.clone();
            tokio::select! {
                biased;
                _=invalidated(access)=>{},
                _=view(&tab,&mut socket,opts,can_operate,&session_id)=>{}
            }
        })
}

async fn close(ws: &mut WebSocket, code: u16, reason: &'static str) {
    let _ = ws
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

async fn view(
    tab: &Tab,
    ws: &mut WebSocket,
    opts: Value,
    can_operate: bool,
    session: &str,
) -> Option<()> {
    let mut rx = tab.events.subscribe();
    let status = tab.request("stream", opts).await.ok()?;
    let mut control = json!({"type":"control","canOperate":can_operate,"controller":"agent","generation":0,"dialog":status["dialog"]});
    let mut size = status["viewport"].clone();
    size["type"] = json!("viewport");
    ws.send(Message::Text(size.to_string().into())).await.ok()?;
    ws.send(Message::Text(control.to_string().into()))
        .await
        .ok()?;
    let mut owner = None;
    let mut awaiting_ack = false;
    loop {
        let msg = tokio::select! {
            event=rx.recv()=>{
                let event=event.ok()?;
                match event["type"].as_str()?{
                    "gone"=>{close(ws,4404,"tab closed").await;return None},
                    "jpeg"=>{
                        if awaiting_ack {continue}
                        let data=STANDARD.decode(event["data"].as_str()?).ok()?;
                        if data.len()>8*1024*1024{return None}
                        awaiting_ack=true;
                        Message::Binary(data.into())
                    }
                    "dialog"=>{control["dialog"]=event["dialog"].clone();Message::Text(control.to_string().into())},
                    "fileChooser" if owner.is_none()=>continue,
                    _=>Message::Text(event.to_string().into())
                }
            }
            data=ws.recv()=>{
                let raw=match data?.ok()? {
                    Message::Text(t)=>t.as_bytes().to_vec(), Message::Binary(b)=>b.to_vec(),
                    Message::Close(_)=>return None,_=>continue
                };
                let Ok(v)=serde_json::from_slice::<Value>(&raw) else{continue};
                match v["type"].as_str(){
                    Some("ack") if awaiting_ack=>{
                        awaiting_ack=false;
                        tab.request("ack",json!({})).await.ok()?;
                        continue
                    }
                    Some("takeControl") if can_operate && owner.is_none()=>{
                        owner=tab.interactive_control(session);
                    }
                    Some("releaseControl") if owner.is_some()=>owner=None,
                    _ if owner.is_some()=>{
                        if let Some((op,args))=input(&v){
                            let _=tab.request(op,args).await;
                        }
                        continue
                    }
                    _=>continue
                }
                control["controller"]=json!(if owner.is_some(){"you"}else{"agent"});
                control["generation"]=json!(control["generation"].as_u64()?+1);
                Message::Text(control.to_string().into())
            }
        };
        ws.send(msg).await.ok()?;
    }
}

fn input(v: &Value) -> Option<(&'static str, Value)> {
    let modifiers = v["modifiers"].as_u64().unwrap_or(0) & 15;
    Some(match v["type"].as_str()? {
        "viewport" | "resize" => {
            let setting = if v["type"] == "viewport" {
                v["setting"].clone()
            } else {
                json!({"_tag":"freeform","width":v["width"],"height":v["height"]})
            };
            let (width, height) = super::rpc::dimensions(&setting).ok()?;
            (
                "resize",
                json!({"width":width,"height":height,"setting":setting}),
            )
        }
        "navigate" => {
            let raw = v["url"].as_str()?;
            let url = reqwest::Url::parse(raw).ok()?;
            if raw.len() > 2048
                || !matches!(url.scheme(), "http" | "https")
                || url.password().is_some()
                || !url.username().is_empty()
            {
                return None;
            }
            ("navigate", json!({"url":url.as_str(),"readiness":"none"}))
        }
        "history" if matches!(v["delta"].as_i64(), Some(-1 | 1)) => {
            ("history", json!({"delta":v["delta"]}))
        }
        "reload" => ("reload", json!({"ignoreCache":v["ignoreCache"]==true})),
        "stopLoading" => ("stopLoading", json!({})),
        "probe" => ("probe", json!({"x":v["x"].as_f64()?,"y":v["y"].as_f64()?})),
        "mouse" => (
            "mouse",
            json!({"type":match v["action"].as_str()?{"down"=>"mousePressed","up"=>"mouseReleased","move"=>"mouseMoved",_=>return None},
            "x":v["x"].as_f64()?,"y":v["y"].as_f64()?,"button":v["button"].as_str().unwrap_or("none"),"clickCount":v["clickCount"].as_u64().unwrap_or(1).min(3),"buttons":v["buttons"].as_u64().unwrap_or(0)&7,"modifiers":modifiers}),
        ),
        "wheel" => (
            "mouse",
            json!({"type":"mouseWheel","x":v["x"].as_f64()?,"y":v["y"].as_f64()?,"deltaX":v["deltaX"].as_f64()?,"deltaY":v["deltaY"].as_f64()?,"modifiers":modifiers}),
        ),
        "text" => ("text", json!({"text":v["text"].as_str()?})),
        "key" => (
            "key",
            json!({"type":if v["action"]=="up"{"keyUp"}else{"keyDown"},"key":v["key"],"code":v["code"],
                "windowsVirtualKeyCode":v["keyCode"].as_u64().unwrap_or(0).min(65535),"modifiers":modifiers,
                "text":if v["action"]=="up"{""}else{v["text"].as_str().unwrap_or("")}}),
        ),
        "dialog" => (
            "dialog",
            json!({"accept":v["accept"].as_bool()?,"promptText":v["promptText"]}),
        ),
        _ => return None,
    })
}

#[test]
fn stream_commands_constrain_destinations_viewports_and_keys() {
    for url in [
        "file:///C:/secret",
        "javascript:alert(1)",
        "https://a:b@example.org/",
    ] {
        assert!(input(&json!({"type":"navigate","url":url})).is_none());
    }
    assert!(input(&json!({"type":"resize","width":3840,"height":3840})).is_none());
    let Some((_, key)) = input(
        &json!({"type":"key","key":"Enter","keyCode":13,"action":"up","text":"\r","modifiers":2}),
    ) else {
        panic!("missing key")
    };
    assert_eq!(key["windowsVirtualKeyCode"], 13);
    assert_eq!(key["modifiers"], 2);
    assert_eq!(key["text"], "");
}
