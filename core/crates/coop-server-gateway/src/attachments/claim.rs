//! Claim pending uploads for thread messages and remap `context.records[*].attachmentId`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{AttachmentStore, FILE_LIMIT, IMAGE_LIMIT, invalid, parse_id, storage_error, valid_text};
use crate::GatewayError;

const MAX_ATTACHMENTS_PER_MESSAGE: usize = 100;
const MAX_IMAGE_TOTAL_BYTES: u64 = 80 * 1024 * 1024;

pub(crate) struct ClaimedAttachments {
    created_files: Vec<PathBuf>,
}

impl ClaimedAttachments {
    pub(crate) fn commit(mut self) {
        self.created_files.clear();
    }

    pub(crate) fn rollback(self) {
        // Drop handles removal of uncommitted claimed files.
    }
}

impl Drop for ClaimedAttachments {
    fn drop(&mut self) {
        for path in &self.created_files {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn thread_attachment_segment(thread_id: &str) -> Result<String, GatewayError> {
    let mut segment = String::new();
    for ch in thread_id.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || (ch == '_' && !segment.is_empty()) {
            segment.push(ch);
        } else if !segment.is_empty() && !segment.ends_with('-') {
            segment.push('-');
        }
        if segment.len() == 80 {
            break;
        }
    }
    let trimmed = segment.trim_end_matches(['-', '_']);
    if trimmed.is_empty() {
        return Err(invalid());
    }
    if trimmed == "pending" {
        return Ok(String::from("_pending"));
    }
    Ok(trimmed.to_owned())
}

fn thread_sha_prefix(thread_id: &str) -> String {
    let hex = format!("{:x}", Sha256::digest(thread_id.as_bytes()));
    hex[..32].to_owned()
}

fn image_ext_for_mime(mime_lower: &str) -> Option<&'static str> {
    match mime_lower {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/avif" => Some("avif"),
        "image/bmp" => Some("bmp"),
        "image/heic" => Some("heic"),
        "image/heif" => Some("heif"),
        "image/tiff" => Some("tiff"),
        _ => None,
    }
}

fn remap_composer_context_attachments(
    context: Option<&mut Value>,
    remapped: &HashMap<String, String>,
) {
    if remapped.is_empty() {
        return;
    }
    let Some(records) = context
        .and_then(Value::as_object_mut)
        .and_then(|ctx| ctx.get_mut("records"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for record in records {
        let Some(id) = record.get("attachmentId").and_then(Value::as_str) else {
            continue;
        };
        if let Some(permanent) = remapped.get(id) {
            record["attachmentId"] = json!(permanent);
        }
    }
}

impl AttachmentStore {
    pub(crate) fn claim_pending(
        &self,
        thread_id: &str,
        attachments: &mut Value,
        context: Option<&mut Value>,
        existing_allowed: &HashSet<String>,
    ) -> Result<ClaimedAttachments, GatewayError> {
        let items = attachments.as_array_mut().ok_or_else(invalid)?;
        if items.is_empty() {
            return Ok(ClaimedAttachments {
                created_files: Vec::new(),
            });
        }
        if items.len() > MAX_ATTACHMENTS_PER_MESSAGE {
            return Err(invalid());
        }
        let segment = thread_attachment_segment(thread_id)?;
        let sha_prefix = thread_sha_prefix(thread_id);
        let mut seen = HashSet::new();
        let mut image_bytes: u64 = 0;
        let mut remapped = HashMap::new();
        let mut created_files = Vec::new();
        for item in items.iter_mut() {
            let id = item["id"].as_str().ok_or_else(invalid)?.to_owned();
            if !seen.insert(id.clone()) {
                return Err(invalid());
            }
            let kind = item["type"].as_str().ok_or_else(invalid)?;
            let is_image = match kind {
                "image" => true,
                "file" => false,
                _ => return Err(invalid()),
            };
            let name = item["name"].as_str().ok_or_else(invalid)?;
            if !valid_text(name, 255) || name.contains(['/', '\\']) {
                return Err(invalid());
            }
            let mime = item["mimeType"].as_str().ok_or_else(invalid)?;
            if !valid_text(mime, 100) {
                return Err(invalid());
            }
            let mime_lower = mime.to_ascii_lowercase();
            let size = item["sizeBytes"].as_u64().filter(|&n| n > 0).ok_or_else(invalid)?;
            if is_image {
                if size > IMAGE_LIMIT {
                    return Err(invalid());
                }
                image_bytes = image_bytes.saturating_add(size);
                if image_bytes > MAX_IMAGE_TOTAL_BYTES {
                    return Err(invalid());
                }
            } else if size > FILE_LIMIT {
                return Err(invalid());
            }
            let path = self.locate(&id).ok_or_else(invalid)?;
            let actual_size = fs::symlink_metadata(&path).map_err(|_| invalid())?.len();
            if actual_size != size {
                return Err(invalid());
            }
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
                .ok_or_else(invalid)?;
            if is_image && image_ext_for_mime(&mime_lower).is_none() {
                return Err(invalid());
            }
            item["mimeType"] = json!(mime_lower);
            if let Some(rest) = id.strip_prefix("pending-") {
                if (rest.len() == 36) != is_image {
                    return Err(invalid());
                }
                let permanent = format!("{segment}-{rest}");
                let dest = self.dir.join(format!("{permanent}.{ext}"));
                if !dest.exists() {
                    fs::copy(&path, &dest).map_err(storage_error)?;
                    created_files.push(dest.clone());
                }
                let sidecar = path.with_added_extension("txt");
                if fs::symlink_metadata(&sidecar).is_ok_and(|m| m.is_file()) {
                    let dest_sidecar = dest.with_added_extension("txt");
                    if !dest_sidecar.exists() && fs::copy(&sidecar, &dest_sidecar).is_ok() {
                        created_files.push(dest_sidecar);
                    }
                }
                item["id"] = json!(permanent);
                remapped.insert(id, permanent);
            } else {
                let (owner, _) = parse_id(&id).ok_or_else(invalid)?;
                if owner != segment && owner != sha_prefix && !existing_allowed.contains(&id) {
                    return Err(invalid());
                }
            }
        }
        remap_composer_context_attachments(context, &remapped);
        Ok(ClaimedAttachments { created_files })
    }

    pub(crate) fn cleanup_deleted_thread(
        &self,
        thread_id: &str,
        live_referenced_ids: &HashSet<String>,
    ) {
        let Ok(segment) = thread_attachment_segment(thread_id) else {
            return;
        };
        let sha_prefix = thread_sha_prefix(thread_id);
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let stem = name.strip_suffix(".txt").unwrap_or(name);
            let Some((id, _)) = stem.rsplit_once('.') else {
                continue;
            };
            if live_referenced_ids.contains(id) {
                continue;
            }
            if let Some((owner, _)) = parse_id(id)
                && (owner == segment || owner == sha_prefix)
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
}
