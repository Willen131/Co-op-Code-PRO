use super::*;
use coop_provider_cursor::cli::{CliEvent, CliSession};
use std::time::Instant;

pub(super) fn arguments(job: &Job) -> Result<Vec<String>> {
    let mut args = vec![
        "--print".into(),
        "--output-format".into(),
        "stream-json".into(),
    ];
    if full(job) {
        args.push("--force".into());
    }
    if model(job)? != "default" {
        args.extend(["--model".into(), model(job)?.into()]);
    }
    if let Some(id) = &job.resume {
        if id.starts_with('-') || id.contains(char::is_control) {
            return Err("invalid Cursor session");
        }
        args.extend(["--resume".into(), id.clone()]);
    }
    Ok(args)
}

pub(super) async fn run(mut pipe: Pipe, job: &Job, state: &mut Turn<'_>) -> Result {
    let prompt_text = if job.requested_compaction() {
        coop_provider_cursor::translate_compact_command(&job.text)
    } else {
        job.text.clone()
    };
    pipe.input
        .write_all(prompt_text.as_bytes())
        .await
        .map_err(|_| "Cursor stdin closed")?;
    drop(pipe.input);
    let mut session = CliSession::default();
    let mut text = String::new();
    let mut last_flush: Option<Instant> = None;
    loop {
        let frame = next_frame(&mut pipe.output).await?;
        match session.decode(&frame, job.resume.as_deref())? {
            CliEvent::Started(id) => running(job, state, id.to_owned()).await?,
            CliEvent::Text(part) => {
                append(&mut text, part)?;
                if last_flush.is_none_or(|t| t.elapsed() >= Duration::from_millis(80)) {
                    if state.messages.is_empty() {
                        state
                            .messages
                            .push((format!("cursor:{}", job.attempt["id"]), String::new()));
                    }
                    state.messages[0].1.clone_from(&text);
                    let _ = state.partial(0).await;
                    last_flush = Some(Instant::now());
                }
            }
            CliEvent::Completed(result) => {
                if !result.is_empty() {
                    text = result.to_owned();
                }
                if job.requested_compaction() {
                    state.compaction.finish(
                        "cursor",
                        &json!({"summary": if text.is_empty() { "Context compacted" } else { &text }}),
                    );
                } else if !text.is_empty() {
                    if state.messages.is_empty() {
                        state
                            .messages
                            .push((format!("cursor:{}", job.attempt["id"]), text));
                    } else {
                        state.messages[0].1 = text;
                    }
                }
                return Ok(());
            }
            CliEvent::Other => {}
        }
    }
}
