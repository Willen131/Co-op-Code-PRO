//! @layer L2
//! @purpose ACP multimodal `image` content block builders from `ResolvedAttachment`
//! @invariants Zero unwrap/expect; std-only base64 encoder; enforces 20 MiB per-image limit
//! @public-surface ACP_MAX_IMAGE_BYTES, is_acp_native_image_mime, acp_supports_image_prompts, build_acp_image_block, build_acp_image_blocks, build_acp_prompt_blocks

use coop_provider_core::ResolvedAttachment;
use serde_json::{Value, json};

use crate::error::AcpProviderError;

/// Maximum per-image byte budget for ACP base64 `image` content blocks (20 MiB).
pub const ACP_MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

/// Returns `true` when `mime_type` is an image MIME accepted natively by ACP `image` blocks.
pub fn is_acp_native_image_mime(mime_type: &str) -> bool {
    let normalized = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Returns `true` when `initialize` capabilities advertise `promptCapabilities.image == true`
/// or when `force_supported` is enabled (such as Grok).
pub fn acp_supports_image_prompts(
    agent_capabilities: Option<&Value>,
    force_supported: bool,
) -> bool {
    if force_supported {
        return true;
    }
    agent_capabilities
        .and_then(|c| c.pointer("/promptCapabilities/image"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// Encodes one `ResolvedAttachment` as an ACP `{ type: "image", data, mimeType }` content block.
pub fn build_acp_image_block(attachment: &ResolvedAttachment) -> Result<Value, AcpProviderError> {
    if !is_acp_native_image_mime(&attachment.mime_type) {
        return Err(AcpProviderError::RequestRejected {
            method: "session/prompt".to_owned(),
            reason: format!("unsupported ACP image MIME type `{}`", attachment.mime_type),
        });
    }
    let meta = std::fs::metadata(&attachment.path).map_err(|err| {
        AcpProviderError::RequestRejected {
            method: "session/prompt".to_owned(),
            reason: format!("failed reading ACP attachment `{}`: {err}", attachment.id),
        }
    })?;
    if !meta.is_file() || meta.len() > ACP_MAX_IMAGE_BYTES {
        return Err(AcpProviderError::RequestRejected {
            method: "session/prompt".to_owned(),
            reason: format!("ACP image attachment `{}` exceeds size limit", attachment.id),
        });
    }
    let bytes = std::fs::read(&attachment.path).map_err(|err| AcpProviderError::RequestRejected {
        method: "session/prompt".to_owned(),
        reason: format!("failed reading ACP attachment `{}`: {err}", attachment.id),
    })?;
    Ok(json!({
        "type": "image",
        "data": encode_base64(&bytes),
        "mimeType": attachment.mime_type,
    }))
}

/// Converts all native image entries in `attachments` into ACP `image` content blocks.
pub fn build_acp_image_blocks(
    attachments: &[ResolvedAttachment],
) -> Result<Vec<Value>, AcpProviderError> {
    let mut blocks = Vec::new();
    for att in attachments {
        if is_acp_native_image_mime(&att.mime_type) {
            blocks.push(build_acp_image_block(att)?);
        }
    }
    Ok(blocks)
}

/// Builds a complete ACP `session/prompt` content block list (`text` + optional `image` blocks).
pub fn build_acp_prompt_blocks(
    text: &str,
    attachments: &[ResolvedAttachment],
    supports_image_prompts: bool,
) -> Result<Vec<Value>, AcpProviderError> {
    let has_native_images = attachments
        .iter()
        .any(|att| is_acp_native_image_mime(&att.mime_type));
    if has_native_images && !supports_image_prompts {
        return Err(AcpProviderError::RequestRejected {
            method: "session/prompt".to_owned(),
            reason: "ACP driver did not negotiate image prompt support".to_owned(),
        });
    }
    let mut blocks = Vec::new();
    if !text.is_empty() || !has_native_images {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    if has_native_images {
        blocks.extend(build_acp_image_blocks(attachments)?);
    }
    Ok(blocks)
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
