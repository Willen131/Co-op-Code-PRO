//! Claim the whole response together so per-message upload limits also apply across questions.
use std::collections::HashSet;

use super::{GatewayError, Value, bad};
use crate::attachments::{AttachmentStore, ClaimedAttachments};
use serde_json::Map;

pub(super) fn claim(
    store: &AttachmentStore,
    thread_id: &str,
    fields: &mut Map<String, Value>,
    existing: &HashSet<String>,
) -> Result<Option<ClaimedAttachments>, GatewayError> {
    let Some(Value::Object(groups)) = fields.remove("attachmentsByQuestionId") else {
        return Err(bad("invalid question attachments"));
    };
    let mut sizes = Vec::new();
    let mut uploads = Vec::new();
    for (id, group) in groups {
        let Value::Array(items) = group else {
            return Err(bad("expected an attachment list per question"));
        };
        if items.is_empty() {
            continue;
        }
        if id.trim().is_empty() || id.len() > 256 || sizes.len() >= 64 {
            return Err(bad("invalid attachment question id"));
        }
        sizes.push((id, items.len()));
        uploads.extend(items);
    }
    if uploads.is_empty() {
        return Ok(None);
    }
    if !fields.contains_key("answers") || fields.contains_key("decision") {
        return Err(bad("attachments require a question answer"));
    }

    let mut batch = Value::Array(uploads);
    let guard = store.claim_question_uploads(thread_id, &mut batch, existing)?;
    let Value::Array(items) = batch else {
        return Err(bad("invalid claimed question attachments"));
    };
    let mut claimed = items.into_iter();
    let mut groups = Map::new();
    let mut references = Map::new();
    for (id, count) in sizes {
        let mut paths = Vec::with_capacity(count);
        let mut group = Vec::with_capacity(count);
        for mut item in claimed.by_ref().take(count) {
            paths.push(attachment_reference(store, &mut item)?);
            group.push(item);
        }
        groups.insert(id.clone(), Value::Array(group));
        references.insert(id, Value::String(paths.join("\n")));
    }
    fields.insert("attachmentsByQuestionId".into(), Value::Object(groups));
    fields.insert(
        "questionAttachmentReferences".into(),
        Value::Object(references),
    );
    Ok(Some(guard))
}

fn attachment_reference(store: &AttachmentStore, item: &mut Value) -> Result<String, GatewayError> {
    // The client cannot nominate a file path. Only the private outbox sees the resolved path.
    let path = item["id"]
        .as_str()
        .and_then(|id| store.locate(id))
        .ok_or_else(|| bad("claimed attachment not found"))?;
    let metadata = item
        .as_object_mut()
        .ok_or_else(|| bad("invalid attachment record"))?;
    metadata.retain(|key, _| {
        matches!(
            key.as_str(),
            "type" | "id" | "name" | "mimeType" | "sizeBytes" | "source"
        )
    });
    path.to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| bad("attachment path cannot be represented"))
}

#[cfg(test)]
#[path = "question_attachments/tests.rs"]
mod tests;
