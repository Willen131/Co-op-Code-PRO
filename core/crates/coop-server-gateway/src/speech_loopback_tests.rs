//! Exercise the authenticated media transport. COOP_SPEECH_TEST_MODELS enables the local GGUF fixture.
use crate::auth::{AuthService, WebSocketTicketUse, random_hex, unix_now_secs};
use crate::ws_rpc_settings::SettingsStore;
use crate::ws_voice::tests::{Window, options};
use crate::ws_voice::{
    DefaultVoiceStreamBackend, VoiceStreamBackend, VoiceWsState, handle_voice_ws_upgrade,
};
use coop_server_runtime::ServerSecretStore;
use coop_sqlite::SqliteKernel;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

type Test<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const MODEL: &str = "handy-computer/whisper-tiny.en-gguf";
const FILE: &str = "whisper-tiny.en-Q8_0.gguf";

async fn audio_and_backend(
    home: &Path,
    cache: Option<PathBuf>,
) -> Test<(Vec<u8>, Arc<dyn VoiceStreamBackend>)> {
    let Some(dir) = cache else {
        return Ok((0.25_f32.to_le_bytes().repeat(16000 * 8), Arc::new(Window)));
    };
    let source = home.join(FILE);
    fs::copy(dir.join(FILE), &source)?;
    {
        let setup = DefaultVoiceStreamBackend::new(home, Arc::new(SettingsStore::open(home)))?
            .local_speech()?
            .ok_or("missing service")?;
        setup
            .clone()
            .control("models/link", json!({"path":source}), true)
            .await?;
        setup
            .clone()
            .control("models/select", json!({"modelId":MODEL}), true)
            .await?;
        setup
            .clone()
            .control("acceleration", json!({"acceleration":"cpu"}), true)
            .await?;
        setup
            .control(
                "model-unload-timeout",
                json!({"timeout":"immediately"}),
                true,
            )
            .await?;
    }
    let backend = DefaultVoiceStreamBackend::new(home, Arc::new(SettingsStore::open(home)))?;
    let speech = backend.local_speech()?.ok_or("missing reopened service")?;
    let status = speech.status()?;
    assert_eq!(status["state"], "ready");
    assert_eq!(status["modelId"], MODEL);
    assert_eq!(status["modelUnloadTimeout"], "immediately");
    assert_eq!(status["acceleration"], "cpu");
    let audio = fs::read(dir.join("jfk.wav"))?;
    if !audio.starts_with(b"RIFF") || audio.get(8..12) != Some(b"WAVE") {
        return Err("not a wave fixture".into());
    }
    let mut chunks = &audio[12..];
    let mut mono = false;
    while let Some((header, rest)) = chunks.split_first_chunk::<8>() {
        let n = u32::from_le_bytes(header[4..].try_into()?) as usize;
        let data = rest.get(..n).ok_or("truncated WAV")?;
        if header.starts_with(b"fmt ") {
            mono = data.starts_with(&[1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0]);
        } else if header.starts_with(b"data") && mono && n.is_multiple_of(2) {
            let bytes = data
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|s| (f32::from(i16::from_le_bytes(*s)) / 32768.).to_le_bytes())
                .collect();
            return Ok((bytes, Arc::new(backend)));
        }
        chunks = rest.get(n + n % 2..).ok_or("invalid WAV length")?;
    }
    Err("expected 16 kHz mono PCM16".into())
}

#[tokio::test]
async fn media_ticket_and_live_transcript_over_loopback() -> Test {
    let home = Home(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tmp")
            .join(format!("voice-{}", random_hex(12))),
    );
    fs::create_dir_all(&home.0)?;
    let cache = std::env::var_os("COOP_SPEECH_TEST_MODELS").map(PathBuf::from);
    let native = cache.is_some();
    let (audio, backend) = audio_and_backend(&home.0, cache).await?;
    let local = backend.local_speech()?;
    let auth = Arc::new(AuthService::new(
        Arc::new(SqliteKernel::open(&home.0.join("db.sqlite"))?),
        Arc::new(ServerSecretStore::new(home.0.join("secrets"))?),
        "test",
        None,
        None,
    )?);
    let state = Arc::new(VoiceWsState {
        auth: auth.clone(),
        backend,
    });
    let router = axum::Router::new()
        .route("/ws/voice", axum::routing::get(handle_voice_ws_upgrade))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let worker = tokio::spawn(async move { axum::serve(listener, router).await });
    let connect = |scope: &str| -> Test<(String, String)> {
        let now = unix_now_secs();
        let (token, _) = auth.issue_session(
            "speech",
            vec![scope.into()],
            "browser-session-cookie",
            None,
            false,
            now,
        )?;
        let session = auth.verify_session_token(&token, now)?;
        let (ticket, _) = auth.issue_ws_ticket(&session, WebSocketTicketUse::Media, now)?;
        Ok((
            format!("ws://{addr}/ws/voice?wsTicket={ticket}"),
            session.session_id,
        ))
    };
    let (denied, _) = connect("orchestration:read")?;
    assert!(
        matches!(connect_async(denied).await,Err(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status()==403)
    );
    let (url, _) = connect("orchestration:operate")?;
    let (mut socket, _) = connect_async(url)
        .await
        .map_err(|_| "voice upgrade failed")?;
    let start = Message::Text(
        json!({"type":"start","options":options()})
            .to_string()
            .into(),
    );
    socket.send(start.clone()).await?;
    let parse = |message: Message| -> Test<Value> { Ok(serde_json::from_str(message.to_text()?)?) };
    assert_eq!(
        parse(socket.next().await.ok_or("no ready")??)?,
        json!({"type":"ready"})
    );
    let mut previews = 0;
    let loaded = local.as_ref().and_then(|s| s.engine.generation());
    if let Some(service) = &local {
        assert!(loaded.is_some());
        assert_eq!(service.status()?["state"], "transcribing");
        assert!(
            service
                .clone()
                .control("models/remove", json!({"modelId":MODEL}), true)
                .await
                .is_err()
        );
    }
    let frames = audio.chunks(32_000);
    let count = frames.len();
    for (i, bytes) in frames.enumerate() {
        socket.send(Message::Binary(bytes.to_vec().into())).await?;
        let reply = parse(socket.next().await.ok_or("missing update")??)?;
        assert_eq!(reply["type"], "update");
        assert_eq!(reply["revision"], i + 1);
        assert_eq!(local.as_ref().and_then(|s| s.engine.generation()), loaded);
        if reply["text"].is_object() {
            let tentative = reply["text"]["tentative"]
                .as_str()
                .ok_or("missing tentative")?;
            let committed = reply["text"]["committed"]
                .as_str()
                .ok_or("missing committed")?;
            previews += usize::from(!tentative.is_empty() || !committed.is_empty());
        }
    }
    socket
        .send(Message::Text(r#"{"type":"finish"}"#.into()))
        .await?;
    let done = parse(socket.next().await.ok_or("no transcript")??)?;
    assert_eq!(done["type"], "finished");
    let text = done["text"]
        .as_str()
        .ok_or("empty transcript")?
        .to_lowercase();
    if native {
        for word in ["fellow", "americans", "ask", "country"] {
            assert!(text.contains(word), "missing {word}");
        }
    }
    assert!(
        matches!(socket.next().await,Some(Ok(Message::Close(Some(c)))) if u16::from(c.code)==1000)
    );
    assert!(previews > 0);
    if let Some(service) = &local {
        assert_eq!(service.engine.generation(), None);
    }
    eprintln!(
        "native={native} samples={} frames={count} previews={previews} final_chars={} close=1000",
        audio.len() / 4,
        text.chars().count()
    );
    let (url, sid) = connect("orchestration:operate")?;
    let (mut revoked, _) = connect_async(url)
        .await
        .map_err(|_| "voice reconnect failed")?;
    revoked.send(start).await?;
    assert_eq!(
        parse(revoked.next().await.ok_or("no ready")??)?["type"],
        "ready"
    );
    auth.revoke_session(&sid, unix_now_secs())?;
    assert!(!matches!(revoked.next().await, Some(Ok(Message::Text(_)))));
    worker.abort();
    let _ = worker.await;
    if let Some(service) = local {
        assert_eq!(service.status()?["state"], "ready");
        service
            .clone()
            .control("models/remove", json!({"modelId":MODEL}), true)
            .await?;
        assert_eq!(service.status()?["state"], "missing-model");
        assert!(!home.0.join("userdata/speech/models").join(FILE).exists());
        assert!(super::valid_file(
            &home.0.join(FILE),
            service.model(MODEL)?
        )?);
        eprintln!(
            "model={MODEL} linked selected reopened busy-guarded unloaded revoked removed source-preserved"
        );
    }
    Ok(())
}
