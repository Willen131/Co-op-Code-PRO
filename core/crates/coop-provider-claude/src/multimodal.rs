//! @layer L2
//! @purpose Claude Code multimodal `content` array builder (base64 images + PDF documents with 32 MiB guard)
//! @invariants Zero unwrap/expect; std-only base64; reserves text + image budget before PDFs
//! @public-surface CLAUDE_MAX_REQUEST_BYTES, CLAUDE_MAX_PDF_BYTES, is_claude_supported_image_mime, is_claude_supported_pdf_mime, build_user_content, build_user_content_with_limit, build_user_content_for_request

use std::collections::HashMap;

use coop_provider_core::{ProviderTurnRequest, ResolvedAttachment};
use serde_json::{Value, json};

use crate::ClaudeProviderError;

/// Total payload budget for a single Claude user message including base64 attachments (32 MiB).
pub const CLAUDE_MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
/// Per-file raw byte limit for inline base64 PDF document blocks (20 MiB).
pub const CLAUDE_MAX_PDF_BYTES: usize = 20 * 1024 * 1024;
const BLOCK_OVERHEAD_BYTES: usize = 128;

fn normalized_mime(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

pub fn is_claude_supported_image_mime(mime_type: &str) -> bool {
    matches!(
        normalized_mime(mime_type).as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

pub fn is_claude_supported_pdf_mime(mime_type: &str) -> bool {
    normalized_mime(mime_type) == "application/pdf"
}

fn estimated_encoded_bytes(raw_len: usize) -> usize {
    raw_len.div_ceil(3).saturating_mul(4).saturating_add(BLOCK_OVERHEAD_BYTES)
}

/// Builds Claude `message.content` (plain string when text-only, block array when attachments apply)
/// while enforcing `max_request_bytes` total payload budget.
pub fn build_user_content_with_limit(
    prompt: &str,
    attachments: &[ResolvedAttachment],
    max_request_bytes: usize,
) -> Result<Value, ClaudeProviderError> {
    if attachments.is_empty() {
        return Ok(Value::String(prompt.to_owned()));
    }
    let mut used_bytes = prompt.len().saturating_add(64);
    let mut images: HashMap<usize, Value> = HashMap::new();

    // Pass 1: reserve all supported image bytes before considering PDF documents.
    for (idx, att) in attachments.iter().enumerate() {
        let mime = normalized_mime(&att.mime_type);
        if !is_claude_supported_image_mime(&mime) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&att.path) else {
            continue;
        };
        let Ok(raw_len) = usize::try_from(meta.len()) else {
            continue;
        };
        if !meta.is_file() || used_bytes.saturating_add(estimated_encoded_bytes(raw_len)) > max_request_bytes {
            continue;
        }
        let bytes = std::fs::read(&att.path)?;
        let retained = estimated_encoded_bytes(bytes.len());
        if used_bytes.saturating_add(retained) > max_request_bytes {
            continue;
        }
        used_bytes = used_bytes.saturating_add(retained);
        images.insert(
            idx,
            json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": mime,
                    "data": encode_base64(&bytes),
                }
            }),
        );
    }

    // Pass 2: emit images and eligible PDFs in original attachment order.
    let mut blocks = Vec::new();
    for (idx, att) in attachments.iter().enumerate() {
        if let Some(image_block) = images.remove(&idx) {
            blocks.push(image_block);
            continue;
        }
        if att.kind != "file"
            || att.source.as_deref() == Some("pasted-text")
            || !is_claude_supported_pdf_mime(&att.mime_type)
        {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&att.path) else {
            continue;
        };
        let Ok(raw_len) = usize::try_from(meta.len()) else {
            continue;
        };
        if !meta.is_file()
            || raw_len > CLAUDE_MAX_PDF_BYTES
            || used_bytes.saturating_add(estimated_encoded_bytes(raw_len)) > max_request_bytes
        {
            continue;
        }
        let bytes = std::fs::read(&att.path)?;
        let retained = estimated_encoded_bytes(bytes.len());
        if bytes.len() > CLAUDE_MAX_PDF_BYTES || used_bytes.saturating_add(retained) > max_request_bytes {
            continue;
        }
        used_bytes = used_bytes.saturating_add(retained);
        blocks.push(json!({
            "type": "document",
            "source": {
                "type": "base64",
                "media_type": "application/pdf",
                "data": encode_base64(&bytes),
            }
        }));
    }

    if blocks.is_empty() {
        return Ok(Value::String(prompt.to_owned()));
    }
    if !prompt.is_empty() {
        blocks.push(json!({ "type": "text", "text": prompt }));
    }
    Ok(Value::Array(blocks))
}

/// Builds Claude `message.content` enforcing the 32 MiB request budget.
pub fn build_user_content(
    prompt: &str,
    attachments: &[ResolvedAttachment],
) -> Result<Value, ClaudeProviderError> {
    build_user_content_with_limit(prompt, attachments, CLAUDE_MAX_REQUEST_BYTES)
}

/// Builds Claude `message.content` directly from a `ProviderTurnRequest`'s `resolved_attachments()`.
pub fn build_user_content_for_request(
    req: &ProviderTurnRequest,
) -> Result<Value, ClaudeProviderError> {
    build_user_content(&req.prompt, &req.resolved_attachments())
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}
