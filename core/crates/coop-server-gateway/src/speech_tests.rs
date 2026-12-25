use super::*;

#[test]
fn no_engine_must_not_return_a_successful_transcript() -> Result<(), Box<dyn std::error::Error>> {
    let pcm = BorrowedPcm16kMono::new(&[0.25])?;
    assert!(
        DefaultVoiceStreamBackend::default()
            .transcribe_pcm_chunk(pcm, true)
            .is_err()
    );
    Ok(())
}

#[test]
fn recording_limit_matches_five_minutes() {
    assert_eq!(MAX_VOICE_PCM_SAMPLES, 16_000 * 300);
}

struct Fake;
impl VoiceStreamBackend for Fake {
    fn transcribe_pcm_chunk(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        is_final: bool,
    ) -> Result<VoiceTranscriptUpdate, GatewayError> {
        assert!(is_final);
        assert_eq!(pcm.samples(), &[0.25, -0.5]);
        Ok(VoiceTranscriptUpdate {
            revision: 1,
            sample_count: 2,
            text: "hello".into(),
            is_final,
        })
    }
}

pub(super) fn options() -> serde_json::Value {
    json!({"speechLanguage":"auto","speechTranslateToEnglish":false,"speechRemoveFillerWords":true,"speechCustomWords":[]})
}

pub(super) struct Window;
impl VoiceStreamBackend for Window {
    fn transcribe_pcm_chunk(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        is_final: bool,
    ) -> Result<VoiceTranscriptUpdate, GatewayError> {
        let len = pcm.samples().len();
        Ok(VoiceTranscriptUpdate {
            revision: 0,
            sample_count: len,
            text: format!("{len}"),
            is_final,
        })
    }
}

#[tokio::test]
async fn stream_produces_bounded_partial_text_and_preserves_the_tail() -> Result<(), GatewayError> {
    let mut stream = Recording::default();
    let backend: Arc<dyn VoiceStreamBackend> = Arc::new(Window);
    let start = Message::Text(
        json!({"type":"start","options":options()})
            .to_string()
            .into(),
    );
    stream.receive(&backend, start).await?;
    let audio = Message::Binary(0.25_f32.to_le_bytes().repeat(16000).into());
    let mut partial = false;
    let mut committed = false;
    for revision in 1..=300 {
        let reply = stream.receive(&backend, audio.clone()).await?;
        assert_eq!(reply["revision"], revision);
        if let Some(text) = reply["text"]["tentative"].as_str() {
            partial |= !text.is_empty();
            committed |= reply["text"]["committed"]
                .as_str()
                .is_some_and(|s| !s.is_empty());
        }
    }
    assert!(
        partial && committed,
        "stream did not publish partial and stable segments"
    );
    assert!(stream.receive(&backend, audio).await.is_err());
    assert_eq!(stream.revision, 300);
    let done = stream
        .receive(&backend, Message::Text(r#"{"type":"finish"}"#.into()))
        .await?;
    let sizes = done["text"]
        .as_str()
        .ok_or_else(|| bad("missing transcript"))?
        .split_whitespace()
        .filter_map(|s| s.parse::<usize>().ok())
        .collect::<Vec<_>>();
    assert!(sizes.len() >= 2);
    assert_eq!(sizes.iter().sum::<usize>(), MAX_VOICE_PCM_SAMPLES);
    Ok(())
}

#[tokio::test]
async fn stream_acknowledges_each_chunk_and_finishes_whole_recording() -> Result<(), GatewayError> {
    let mut stream = Recording::default();
    let backend: Arc<dyn VoiceStreamBackend> = Arc::new(Fake);
    let start = Message::Text(
        json!({"type":"start","options":options()})
            .to_string()
            .into(),
    );
    let finish = Message::Text(r#"{"type":"finish"}"#.into());
    let audio = Message::Binary(0.25_f32.to_le_bytes().to_vec().into());
    for invalid in [
        audio.clone(),
        finish.clone(),
        Message::Text(r#"{"type":"start","options":{}}"#.into()),
    ] {
        assert!(stream.receive(&backend, invalid).await.is_err());
    }
    assert_eq!(
        stream.receive(&backend, start.clone()).await?,
        json!({"type":"ready"})
    );
    assert!(stream.receive(&backend, start).await.is_err());
    assert!(
        stream
            .receive(&backend, Message::Text("finalize".into()))
            .await
            .is_err()
    );
    assert!(
        stream
            .receive(&backend, Message::Binary(vec![0; 64004].into()))
            .await
            .is_err()
    );
    assert_eq!(
        stream.receive(&backend, audio).await?,
        json!({"type":"update","text":null,"revision":1})
    );
    assert_eq!(
        stream
            .receive(
                &backend,
                Message::Binary((-0.5_f32).to_le_bytes().to_vec().into())
            )
            .await?,
        json!({"type":"update","text":null,"revision":2})
    );
    assert_eq!(
        stream.receive(&backend, finish).await?,
        json!({"type":"finished","text":"hello"})
    );
    Ok(())
}

#[tokio::test]
async fn http_accepts_only_framed_pcm_and_returns_contract_text() -> Result<(), GatewayError> {
    let backend: Arc<dyn VoiceStreamBackend> = Arc::new(Fake);
    let mut body = Vec::new();
    let options = options().to_string();
    body.extend((options.len() as u32).to_le_bytes());
    body.extend(options.as_bytes());
    body.extend(0.25_f32.to_le_bytes());
    body.extend((-0.5_f32).to_le_bytes());
    assert_eq!(
        speech::transcribe(&backend, body.into()).await?,
        json!({"text":"hello"})
    );
    assert!(
        speech::transcribe(&backend, vec![0; 8].into())
            .await
            .is_err()
    );
    Ok(())
}
