//! Provider turn admission helpers: context projection, resumable session lookup, missed turns.
use super::{EventSink, RuntimeError};
use coop_context_diet::{
    COMPOSER_CONTEXT_MAX_RECORDS, expand_assistant_citations_for_provider,
    format_message_with_attachment_paths, project_composer_context_for_provider,
    with_message_sender_note,
};
use coop_provider_core::ResolvedAttachment;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub(super) struct ResumeLookup {
    pub session_id: Option<String>,
    pub wrong_root: bool,
}

fn infer_mime_type(record: &Value, path: &Path) -> String {
    if let Some(mime) = record["mimeType"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return mime.to_owned();
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("txt" | "md" | "log") => "text/plain",
        Some("json") => "application/json",
        _ if record["type"] == "image" => "image/png",
        _ => "application/octet-stream",
    }
    .to_owned()
}

fn is_native_multimodal_image(mime: &str) -> bool {
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

fn synthesize_legacy_context(
    text: &str,
    context: &Value,
    attachments: &[Value],
) -> Option<(String, Value)> {
    let records = context.get("records")?.as_array()?;
    if records.is_empty() || text.contains("](coop-context://v1/") {
        return None;
    }
    let mut normalized = Vec::with_capacity(records.len());
    let mut refs = Vec::new();
    for (idx, rec) in records.iter().enumerate() {
        let Some(mut obj) = rec.as_object().cloned() else {
            continue;
        };
        let Some(kind) = obj.get("kind").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let cid = obj
            .get("contextId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("ctx-{idx}"), str::to_owned);
        obj.insert("contextId".into(), json!(cid));
        if kind == "terminal" {
            obj.entry("terminalLabel").or_insert_with(|| json!("terminal"));
            let lines = obj
                .get("text")
                .and_then(Value::as_str)
                .map_or(1, |s| s.lines().count().max(1) as u64);
            obj.entry("lineStart").or_insert_with(|| json!(1));
            obj.entry("lineEnd").or_insert_with(|| json!(lines));
        } else if matches!(kind.as_str(), "image" | "file") {
            let att_id = obj
                .get("attachmentId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let matched = attachments.iter().find(|a| a["id"].as_str() == Some(att_id.as_str()));
            let att_name = matched
                .and_then(|a| a["name"].as_str())
                .unwrap_or(att_id.as_str())
                .to_owned();
            let att_mime = matched
                .and_then(|a| a["mimeType"].as_str())
                .unwrap_or(if kind == "image" {
                    "image/png"
                } else {
                    "application/octet-stream"
                })
                .to_owned();
            obj.entry("name").or_insert_with(|| json!(att_name));
            obj.entry("mimeType").or_insert_with(|| json!(att_mime));
            obj.entry("sizeBytes").or_insert_with(|| json!(0));
        }
        let label = obj
            .get("path")
            .or_else(|| obj.get("name"))
            .or_else(|| obj.get("terminalLabel"))
            .and_then(Value::as_str)
            .unwrap_or(&kind)
            .to_owned();
        refs.push(format!("[{label}](coop-context://v1/{kind}/{cid})"));
        normalized.push(Value::Object(obj));
    }
    if refs.is_empty() {
        return None;
    }
    let next_text = if text.is_empty() {
        refs.join(" ")
    } else {
        format!("{}\n\n{text}", refs.join(" "))
    };
    Some((next_text, json!({"version": 1, "records": normalized})))
}

pub(super) fn with_context(
    message: &Value,
    text: &str,
    paths: Vec<PathBuf>,
    native_images: bool,
) -> Result<(String, Vec<PathBuf>, Vec<ResolvedAttachment>), RuntimeError> {
    let attachments = message["attachments"]
        .as_array()
        .ok_or_else(|| error("Missing attachments"))?;
    if attachments.len() != paths.len() {
        return Err(error("Attachment count mismatch"));
    }
    let context = &message["context"];
    let context_opt = if context.is_null() {
        None
    } else {
        let records = context["records"]
            .as_array()
            .filter(|a| context["version"] == 1 && a.len() <= COMPOSER_CONTEXT_MAX_RECORDS)
            .ok_or_else(|| error("Invalid composer context"))?;
        for record in records {
            let Some(kind) = record["kind"].as_str() else {
                continue;
            };
            if matches!(kind, "image" | "file")
                && !attachments.iter().any(|a| {
                    a["type"] == kind && a["id"].is_string() && a["id"] == record["attachmentId"]
                })
            {
                return Err(error("Unbound context attachment"));
            }
        }
        Some(context)
    };

    let mut native_image_paths = Vec::new();
    let mut resolved = Vec::with_capacity(paths.len());
    let mut path_attachments = Vec::new();
    for (idx, (record, path)) in attachments.iter().zip(paths).enumerate() {
        let kind = record["type"].as_str().unwrap_or("file").to_owned();
        let id = record["id"]
            .as_str()
            .map_or_else(|| format!("att-{idx}"), str::to_owned);
        let name = record["name"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| path.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .unwrap_or_else(|| id.clone());
        let mime_type = infer_mime_type(record, &path);
        let sidecar = PathBuf::from(format!("{}.txt", path.display()));
        let extracted_text_path = sidecar.is_file().then_some(sidecar);
        let source = record.get("source").and_then(|v| {
            v.as_str()
                .map(str::to_owned)
                .or_else(|| (!v.is_null()).then(|| v.to_string()))
        });
        let as_native_image = native_images && kind == "image" && is_native_multimodal_image(&mime_type);
        if as_native_image {
            native_image_paths.push(path.clone());
        } else {
            let mut enriched = record.clone();
            if let Some(obj) = enriched.as_object_mut() {
                obj.entry("name").or_insert_with(|| json!(name));
                obj.insert("path".into(), json!(path.to_string_lossy()));
                if let Some(txt) = &extracted_text_path {
                    obj.insert("extractedTextPath".into(), json!(txt.to_string_lossy()));
                }
            }
            path_attachments.push(enriched);
        }
        resolved.push(ResolvedAttachment {
            id,
            kind,
            name,
            mime_type,
            path,
            extracted_text_path,
            source,
        });
    }

    let with_sender = with_message_sender_note(text, message);
    let projected = if let Some(ctx) = context_opt {
        if let Some((synth_text, synth_ctx)) = synthesize_legacy_context(&with_sender, ctx, attachments) {
            project_composer_context_for_provider(&synth_text, Some(&synth_ctx))
        } else {
            project_composer_context_for_provider(&with_sender, Some(ctx))
        }
    } else {
        project_composer_context_for_provider(&with_sender, None)
    };
    let with_attachments = format_message_with_attachment_paths(&projected, &path_attachments);
    let bounded = expand_assistant_citations_for_provider(&with_attachments).map_err(error)?;
    Ok((bounded, native_image_paths, resolved))
}

pub(super) fn error(reason: impl ToString) -> RuntimeError {
    RuntimeError::Effect {
        effect: "provider-turn.start".into(),
        reason: reason.to_string(),
    }
}

pub fn can_resume_latest(sink: &EventSink, tid: &str, cwd: &Path) -> bool {
    can_resume_latest_for(sink, tid, cwd, "codex", "codex")
}

pub fn can_resume_latest_for(
    sink: &EventSink,
    tid: &str,
    cwd: &Path,
    instance: &str,
    driver: &str,
) -> bool {
    matches!(
        previous_session(sink, tid, None, cwd, instance, driver),
        Ok(ResumeLookup {
            session_id: Some(_),
            ..
        })
    )
}

pub(super) fn previous_session(
    sink: &EventSink,
    tid: &str,
    provider_thread: Option<&str>,
    cwd: &Path,
    instance: &str,
    driver: &str,
) -> Result<ResumeLookup, RuntimeError> {
    let id: Option<String> = sink
        .kernel()
        .read(|db| {
            Ok(db.query_row(
                "SELECT (SELECT json_extract(a.payload_json,'$.nativeThreadId')
                 FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=r.thread_id AND a.run_id=r.run_id
                   AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
                 JOIN orchestration_v2_projection_provider_threads p ON p.thread_id=r.thread_id AND p.provider_thread_id=r.provider_thread_id
                 JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
                 LEFT JOIN projection_projects j ON j.project_id=t.project_id
                 WHERE r.thread_id=?1 AND r.provider_thread_id=coalesce(?2,t.active_provider_thread_id)
                   AND a.provider_thread_id=r.provider_thread_id AND p.provider_instance_id=?4
                   AND json_extract(p.payload_json,'$.nativeThreadRef.strength')='strong'
                   AND p.driver=?5 AND coalesce(json_extract(p.payload_json,'$.nativeThreadRef.driver'),p.driver)=?5
                   AND json_extract(p.payload_json,'$.nativeThreadRef.nativeId')=json_extract(a.payload_json,'$.nativeThreadId')
                   AND r.status IN ('completed','interrupted','failed')
                   AND a.status=r.status AND a.provider_instance_id=?4 AND r.provider_instance_id=?4
                   AND coalesce(json_extract(a.payload_json,'$.nativeWorkspaceRoot'),json_extract(t.payload_json,'$.worktreePath'),j.workspace_root)=?3
                   ORDER BY r.completed_at DESC,r.ordinal DESC LIMIT 1)",
                (tid, provider_thread, cwd.to_str(), instance, driver),
                |r| r.get(0),
            )?)
        })
        .map_err(error)?;
    let session_id = id.filter(|id| !id.trim().is_empty());
    let mut wrong_root = false;
    if session_id.is_none()
        && let Some(pt) = provider_thread
    {
        wrong_root = sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_run_attempts a
                     JOIN orchestration_v2_projection_provider_threads p
                       ON a.provider_thread_id=p.provider_thread_id AND a.thread_id=p.thread_id
                     WHERE a.thread_id=?1 AND a.provider_thread_id=?2 AND a.provider_instance_id=?3
                       AND json_extract(a.payload_json,'$.nativeWorkspaceRoot')<>?4
                       AND json_extract(p.payload_json,'$.nativeThreadRef.strength')='strong'
                       AND json_extract(a.payload_json,'$.nativeThreadId')=json_extract(p.payload_json,'$.nativeThreadRef.nativeId'))",
                    (tid, pt, instance, cwd.to_str()),
                    |r| r.get(0),
                )?)
            })
            .map_err(error)?;
    }
    Ok(ResumeLookup {
        session_id,
        wrong_root,
    })
}

pub(super) fn missed_unsent_turns(
    sink: &EventSink,
    tid: &str,
    provider_thread: &str,
    current_run_id: &str,
) -> Result<Vec<String>, RuntimeError> {
    sink.kernel()
        .read(|db| {
            let mut stmt = db.prepare(
                "SELECT json_extract(m.payload_json,'$.text')
                 FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_messages m
                   ON m.thread_id=r.thread_id AND m.message_id=json_extract(r.payload_json,'$.userMessageId')
                 WHERE r.thread_id=?1 AND r.provider_thread_id=?2 AND r.run_id<>?3
                   AND r.status IN ('failed','interrupted')
                   AND r.ordinal > coalesce((
                       SELECT MAX(r2.ordinal) FROM orchestration_v2_projection_runs r2
                       JOIN orchestration_v2_projection_provider_turns pt
                         ON pt.thread_id=r2.thread_id AND pt.provider_thread_id=r2.provider_thread_id
                        AND pt.run_attempt_id=json_extract(r2.payload_json,'$.activeAttemptId')
                       WHERE r2.thread_id=?1 AND r2.provider_thread_id=?2 AND r2.status='completed'
                   ), 0)
                   AND NOT EXISTS(
                       SELECT 1 FROM orchestration_v2_projection_provider_turns pt
                       WHERE pt.thread_id=r.thread_id AND pt.provider_thread_id=r.provider_thread_id
                         AND pt.run_attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
                   )
                 ORDER BY r.ordinal ASC LIMIT 5",
            )?;
            let mut texts = Vec::new();
            let mut total = 0usize;
            for row in stmt.query_map((tid, provider_thread, current_run_id), |r| {
                r.get::<_, Option<String>>(0)
            })? {
                if let Some(t) = row?.filter(|s| !s.trim().is_empty()) {
                    if total.saturating_add(t.len()) > 16_384 {
                        break;
                    }
                    total += t.len();
                    texts.push(t);
                }
            }
            Ok(texts)
        })
        .map_err(error)
}
