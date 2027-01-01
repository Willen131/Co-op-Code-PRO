//! Read only image headers for file previews. Dynamic tool images are bounded by the wire contract.
use super::{
    IMAGE_LIMIT, SqliteKernel, Value, json,
    sources::{Asset, Content},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::io::Read;

pub(super) fn tool_image(
    db: &SqliteKernel,
    thread: &str,
    item: &str,
    index: usize,
) -> Option<Asset> {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
             JOIN orchestration_v2_projection_threads t ON i.thread_id=t.thread_id
             WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.type='dynamic_tool'
             AND t.deleted_at IS NULL AND octet_length(i.payload_json)<=?3",
            (item, thread, 112 * 1024 * 1024),
            |row| {
                let raw = row.get_ref(0)?.as_str()?;
                Ok(serde_json::from_str::<Value>(raw)
                    .ok()
                    .and_then(|v| decode_output(&v["output"], index)))
            },
        )?)
    })
    .ok()
    .flatten()
}

// Mirrors packages/shared/src/toolOutput.ts, including image placeholders without data.
fn image_block(block: &Value) -> Option<(&'static str, Option<&str>)> {
    if block["type"] != "image" {
        return None;
    }
    let source = &block["source"];
    let (mime, data) = if source.is_object() || source.is_array() {
        if source["type"] != "base64" {
            return None;
        }
        (&source["media_type"], &source["data"])
    } else {
        (&block["mimeType"], &block["data"])
    };
    let mime = match mime.as_str()?.to_ascii_lowercase().as_str() {
        "image/gif" => "image/gif",
        "image/jpeg" => "image/jpeg",
        "image/png" => "image/png",
        "image/webp" => "image/webp",
        _ => return None,
    };
    Some((mime, data.as_str()))
}

fn decode_output(output: &Value, index: usize) -> Option<Asset> {
    let blocks = output
        .as_array()
        .or_else(|| output["content"].as_array())
        .map_or_else(|| std::slice::from_ref(output), Vec::as_slice);
    let (mime, encoded) = blocks.iter().filter_map(image_block).take(8).nth(index)?;
    let encoded = encoded?;
    if encoded.len() as u64 > IMAGE_LIMIT.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    if bytes.len() as u64 > IMAGE_LIMIT || crate::mobile_files_fs::sniff_file_mime(&bytes) != mime {
        return None;
    }
    Some(Asset {
        size: bytes.len() as u64,
        revision: format!("{:x}", Sha256::digest(&bytes)),
        content: Content::Image(bytes),
        name: format!("image-{index}.{}", mime.strip_prefix("image/")?),
        mime,
        source_path: None,
    })
}

pub(super) fn dimensions(asset: &mut Asset) -> Option<Value> {
    if !asset.mime.starts_with("image/") {
        return None;
    }
    let mut prefix = Vec::new();
    let bytes = match &mut asset.content {
        Content::File(file) => {
            file.take(64 * 1024).read_to_end(&mut prefix).ok()?;
            prefix.as_slice()
        }
        Content::Image(data) => data.as_slice(),
    };
    let (width, height) = size(bytes)?;
    (width > 0 && height > 0).then(|| json!({ "width":width, "height":height }))
}

fn size(b: &[u8]) -> Option<(u32, u32)> {
    let le16 = |i| {
        Some(u32::from(u16::from_le_bytes(
            b.get(i..i + 2)?.try_into().ok()?,
        )))
    };
    let le24 = |i| Some(le16(i)? | (u32::from(*b.get(i + 2)?) << 16));
    match crate::mobile_files_fs::sniff_file_mime(b) {
        "image/png" if b.get(12..16)? == b"IHDR" => Some((
            u32::from_be_bytes(b.get(16..20)?.try_into().ok()?),
            u32::from_be_bytes(b.get(20..24)?.try_into().ok()?),
        )),
        "image/gif" => Some((le16(6)?, le16(8)?)),
        "image/jpeg" => jpeg_size(&b[2..]),
        "image/webp" => match b.get(12..16)? {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8 " if b.get(23..26)? == [0x9d, 1, 0x2a] => {
                Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff))
            }
            b"VP8L" if *b.get(20)? == 0x2f => {
                Some(((le16(21)? & 0x3fff) + 1, ((le24(22)? >> 6) & 0x3fff) + 1))
            }
            _ => None,
        },
        _ if b.starts_with(b"BM") => Some((
            u32::from_le_bytes(b.get(18..22)?.try_into().ok()?),
            i32::from_le_bytes(b.get(22..26)?.try_into().ok()?).unsigned_abs(),
        )),
        _ if b.starts_with(&[0, 0, 1, 0]) => Some((
            u32::from(*b.get(6)?).wrapping_sub(1) % 256 + 1,
            u32::from(*b.get(7)?).wrapping_sub(1) % 256 + 1,
        )),
        _ => None,
    }
}

fn jpeg_size(mut bytes: &[u8]) -> Option<(u32, u32)> {
    while bytes.first() == Some(&0xff) {
        bytes = bytes.strip_prefix(&[0xff])?;
        while bytes.first() == Some(&0xff) {
            bytes = &bytes[1..];
        }
        let marker = *bytes.first()?;
        let len = usize::from(u16::from_be_bytes(bytes.get(1..3)?.try_into().ok()?));
        if len < 2 || matches!(marker, 0xd9 | 0xda) {
            break;
        }
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) && len >= 7 {
            return Some((
                u32::from(u16::from_be_bytes(bytes.get(6..8)?.try_into().ok()?)),
                u32::from(u16::from_be_bytes(bytes.get(4..6)?.try_into().ok()?)),
            ));
        }
        bytes = bytes.get(1 + len..)?;
    }
    None
}
