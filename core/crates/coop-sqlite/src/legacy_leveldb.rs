//! @layer L1
//! @purpose Read-only pure-Rust Chromium LevelDB localStorage allowlist extractor (.ldb/.sst + .log + Snappy)
//! @invariants Zero external LevelDB/Snappy C deps; never mutates live Electron LevelDB; zero unwrap/expect/todo; <= 600 LOC
//! @public-surface LEGACY_LEVELDB_SENTINEL, LEGACY_LOCAL_STORAGE_ALLOWLIST, LevelDbError, stage_legacy_ui, extract_legacy_ui_local_storage, extract_legacy_ui_local_storage_from_dir

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

#[path = "legacy_ui.rs"]
mod legacy_ui;

pub use legacy_ui::LEGACY_LOCAL_STORAGE_ALLOWLIST;

pub const LEGACY_LEVELDB_SENTINEL: &str = "coop:legacy-leveldb-migrated:v2";
pub const LEGACY_UI_FILE: &str = "legacy-ui-v2.json";
const SST_FOOTER_LEN: usize = 48;
const SST_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const LOG_BLOCK_SIZE: usize = 32_768;
const LOG_HEADER_LEN: usize = 7;
const MAX_SNAPPY_OUTPUT: usize = 64 * 1024 * 1024;
const INTERNAL_KEY_TRAILER_LEN: usize = 8;
const VALUE_TYPE_DELETION: u8 = 0;
const VALUE_TYPE_VALUE: u8 = 1;

#[derive(Debug, thiserror::Error)]
pub enum LevelDbError {
    #[error("invalid LevelDB data: {0}")]
    Corrupt(&'static str),
    #[error("unsupported compression type {0}")]
    UnsupportedCompression(u8),
    #[error("io error during {op}: {source}")]
    Io {
        op: &'static str,
        #[source]
        source: std::io::Error,
    },
}

pub fn is_allowlisted_key(key: &str) -> bool {
    LEGACY_LOCAL_STORAGE_ALLOWLIST.contains(&key)
}

pub fn is_allowed_origin(origin: &str) -> bool {
    origin == "coop-code://app"
}

/// Called only in the private staging directory before the userdata promotion.
pub fn stage_legacy_ui(source: &Path, stage: &Path) -> std::io::Result<()> {
    let entries = extract_legacy_ui_local_storage(source);
    let bytes = serde_json::to_vec(&entries).map_err(std::io::Error::other)?;
    let mut file = fs::File::create_new(stage.join(LEGACY_UI_FILE))?;
    std::io::Write::write_all(&mut file, &bytes)?;
    file.sync_all()
}

fn regular_path(path: &Path, directory: bool) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    }
}

pub fn extract_legacy_ui_local_storage(home_dir: &Path) -> BTreeMap<String, String> {
    let userdata = home_dir.join("userdata");
    let staged = userdata.join(LEGACY_UI_FILE);
    if regular_path(&userdata, true) && regular_path(&staged, false) {
        return fs::read(staged)
            .ok()
            .and_then(|data| serde_json::from_slice::<BTreeMap<String, String>>(&data).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(k, v)| legacy_ui::sanitize(&k, &v).map(|v| (k, v)))
            .collect();
    }
    for base in [userdata, home_dir.to_path_buf()] {
        let profile = base.join("desktop-userdata");
        let storage = profile.join("Local Storage");
        let dir = storage.join("leveldb");
        if [&base, &profile, &storage, &dir]
            .into_iter()
            .all(|p| regular_path(p, true))
        {
            return extract_legacy_ui_local_storage_from_dir(&dir).unwrap_or_default();
        }
    }
    BTreeMap::new()
}

type RawEntryMap = BTreeMap<String, (u64, Option<String>)>;

/// Scan numeric tables and WAL files in place without opening the DB or staging a profile copy.
pub fn extract_legacy_ui_local_storage_from_dir(
    leveldb_dir: &Path,
) -> Result<BTreeMap<String, String>, LevelDbError> {
    if !regular_path(leveldb_dir, true) {
        return Ok(BTreeMap::new());
    }
    let mut entries = RawEntryMap::new();
    let files = fs::read_dir(leveldb_dir).map_err(|source| LevelDbError::Io {
        op: "read leveldb dir",
        source,
    })?;
    for file in files {
        let file = file.map_err(|source| LevelDbError::Io {
            op: "iterate leveldb dir",
            source,
        })?;
        let path = file.path();
        let extension = path.extension().and_then(|e| e.to_str());
        if !matches!(extension, Some("ldb" | "sst" | "log"))
            || !path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            || !regular_path(&path, false)
        {
            continue;
        }
        let bytes = fs::read(&path).map_err(|source| LevelDbError::Io {
            op: "read leveldb data",
            source,
        })?;
        if extension == Some("log") {
            parse_log_file(&bytes, &mut entries)?;
        } else {
            parse_sstable(&bytes, &mut entries)?;
        }
    }
    Ok(entries
        .into_iter()
        .filter_map(|(k, (_, v))| v.map(|v| (k, v)))
        .collect())
}

fn record_entry(entries: &mut RawEntryMap, user_key: &[u8], seq: u64, kind: u8, val: &[u8]) {
    if user_key.len() > 256 {
        return;
    }
    let Some((origin, key)) = decode_chromium_ls_key(user_key) else {
        return;
    };
    if !is_allowed_origin(&origin)
        || !is_allowlisted_key(&key)
        || entries
            .get(&key)
            .is_some_and(|(previous, _)| *previous >= seq)
    {
        return;
    }
    // A deletion or rejected replacement still supersedes every older encoding of this key.
    let value = if kind == VALUE_TYPE_VALUE && val.len() <= 2 * 1024 * 1024 {
        decode_chromium_string(val).and_then(|s| legacy_ui::sanitize(&key, &s))
    } else {
        None
    };
    entries.insert(key, (seq, value));
}

pub(crate) fn decode_chromium_ls_key(raw: &[u8]) -> Option<(String, String)> {
    if raw.first() != Some(&b'_') {
        return None;
    }
    let rest = &raw[1..];
    let sep = rest.iter().position(|b| *b == 0)?;
    let origin = std::str::from_utf8(&rest[..sep]).ok()?.to_owned();
    let key_bytes = &rest[sep + 1..];
    let ls_key = decode_chromium_string(key_bytes)?;
    Some((origin, ls_key))
}

pub(crate) fn decode_chromium_string(raw: &[u8]) -> Option<String> {
    let (&tag, payload) = raw.split_first()?;
    match tag {
        0 => {
            if !payload.len().is_multiple_of(2) {
                return None;
            }
            let units: Vec<u16> = payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_le_bytes(pair))
                .collect();
            String::from_utf16(&units).ok()
        }
        1 => Some(payload.iter().map(|&b| char::from(b)).collect()),
        _ => None,
    }
}

fn read_varint64(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    while *pos < buf.len() && shift <= 63 {
        let byte = buf[*pos];
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

fn read_block_handle(buf: &[u8], pos: &mut usize) -> Option<(usize, usize)> {
    let offset = usize::try_from(read_varint64(buf, pos)?).ok()?;
    let size = usize::try_from(read_varint64(buf, pos)?).ok()?;
    Some((offset, size))
}

fn read_sst_block(data: &[u8], offset: usize, size: usize) -> Result<Vec<u8>, LevelDbError> {
    let end = offset
        .checked_add(size)
        .ok_or(LevelDbError::Corrupt("block overflow"))?;
    let comp_pos = end;
    if comp_pos >= data.len() {
        return Err(LevelDbError::Corrupt("block out of bounds"));
    }
    let raw = &data[offset..end];
    match data[comp_pos] {
        0 => Ok(raw.to_vec()),
        1 => snappy_decompress(raw),
        other => Err(LevelDbError::UnsupportedCompression(other)),
    }
}

fn iterate_block(block: &[u8], mut on_entry: impl FnMut(&[u8], &[u8])) -> Result<(), LevelDbError> {
    if block.len() < 4 {
        return Err(LevelDbError::Corrupt("block shorter than restart count"));
    }
    let count_pos = block.len() - 4;
    let num_restarts = u32::from_le_bytes([
        block[count_pos],
        block[count_pos + 1],
        block[count_pos + 2],
        block[count_pos + 3],
    ]) as usize;
    let restarts_bytes = num_restarts
        .checked_mul(4)
        .ok_or(LevelDbError::Corrupt("restart array overflow"))?;
    let limit = count_pos
        .checked_sub(restarts_bytes)
        .ok_or(LevelDbError::Corrupt("restart array exceeds block"))?;
    let mut pos = 0usize;
    let mut last_key = Vec::new();
    while pos < limit {
        let shared = usize::try_from(
            read_varint64(block, &mut pos).ok_or(LevelDbError::Corrupt("bad shared len"))?,
        )
        .map_err(|_| LevelDbError::Corrupt("shared len overflow"))?;
        let non_shared = usize::try_from(
            read_varint64(block, &mut pos).ok_or(LevelDbError::Corrupt("bad non_shared len"))?,
        )
        .map_err(|_| LevelDbError::Corrupt("non_shared len overflow"))?;
        let val_len = usize::try_from(
            read_varint64(block, &mut pos).ok_or(LevelDbError::Corrupt("bad val len"))?,
        )
        .map_err(|_| LevelDbError::Corrupt("val len overflow"))?;
        if shared > last_key.len() {
            return Err(LevelDbError::Corrupt("shared exceeds previous key"));
        }
        let key_end = pos
            .checked_add(non_shared)
            .ok_or(LevelDbError::Corrupt("key overflow"))?;
        let val_end = key_end
            .checked_add(val_len)
            .ok_or(LevelDbError::Corrupt("val overflow"))?;
        if val_end > limit {
            return Err(LevelDbError::Corrupt("entry exceeds block limit"));
        }
        last_key.truncate(shared);
        last_key.extend_from_slice(&block[pos..key_end]);
        on_entry(&last_key, &block[key_end..val_end]);
        pos = val_end;
    }
    Ok(())
}

/// Parses an SSTable (`.ldb`/`.sst`) into `entries`, resolving by highest LevelDB sequence number.
pub(crate) fn parse_sstable(data: &[u8], entries: &mut RawEntryMap) -> Result<(), LevelDbError> {
    if data.len() < SST_FOOTER_LEN {
        return Err(LevelDbError::Corrupt("sstable smaller than footer"));
    }
    let footer = &data[data.len() - SST_FOOTER_LEN..];
    let magic = u64::from_le_bytes([
        footer[40], footer[41], footer[42], footer[43], footer[44], footer[45], footer[46],
        footer[47],
    ]);
    if magic != SST_MAGIC {
        return Err(LevelDbError::Corrupt("invalid sstable magic"));
    }
    let mut fpos = 0usize;
    let _meta = read_block_handle(footer, &mut fpos)
        .ok_or(LevelDbError::Corrupt("invalid metaindex handle"))?;
    let (idx_off, idx_size) = read_block_handle(footer, &mut fpos)
        .ok_or(LevelDbError::Corrupt("invalid index handle"))?;
    let index_block = read_sst_block(data, idx_off, idx_size)?;
    let mut data_handles = Vec::new();
    iterate_block(&index_block, |_k, v| {
        let mut hpos = 0usize;
        if let Some(handle) = read_block_handle(v, &mut hpos) {
            data_handles.push(handle);
        }
    })?;
    for (off, size) in data_handles {
        let Ok(block) = read_sst_block(data, off, size) else {
            continue;
        };
        let _ = iterate_block(&block, |ikey, val| {
            if ikey.len() < INTERNAL_KEY_TRAILER_LEN {
                return;
            }
            let split = ikey.len() - INTERNAL_KEY_TRAILER_LEN;
            let t = &ikey[split..];
            let tag = u64::from_le_bytes([t[0], t[1], t[2], t[3], t[4], t[5], t[6], t[7]]);
            let seq = tag >> 8;
            let kind = (tag & 0xff) as u8;
            if kind == VALUE_TYPE_VALUE || kind == VALUE_TYPE_DELETION {
                record_entry(entries, &ikey[..split], seq, kind, val);
            }
        });
    }
    Ok(())
}

/// Parses a LevelDB WAL (`.log`) file (32 KiB framed records) into `entries`.
pub(crate) fn parse_log_file(data: &[u8], entries: &mut RawEntryMap) -> Result<(), LevelDbError> {
    let mut block_off = 0usize;
    let mut fragment = Vec::new();
    let mut in_frag = false;
    while block_off < data.len() {
        let block_end = (block_off + LOG_BLOCK_SIZE).min(data.len());
        let mut pos = block_off;
        while pos + LOG_HEADER_LEN <= block_end {
            let len = u16::from_le_bytes([data[pos + 4], data[pos + 5]]) as usize;
            let rec_type = data[pos + 6];
            pos += LOG_HEADER_LEN;
            if rec_type == 0 {
                break;
            }
            let payload_end = pos
                .checked_add(len)
                .ok_or(LevelDbError::Corrupt("log len overflow"))?;
            if payload_end > block_end {
                break;
            }
            let slice = &data[pos..payload_end];
            pos = payload_end;
            match rec_type {
                1 => {
                    fragment.clear();
                    in_frag = false;
                    parse_write_batch(slice, entries);
                }
                2 => {
                    fragment.clear();
                    fragment.extend_from_slice(slice);
                    in_frag = true;
                }
                3 if in_frag => {
                    fragment.extend_from_slice(slice);
                }
                4 if in_frag => {
                    fragment.extend_from_slice(slice);
                    parse_write_batch(&fragment, entries);
                    fragment.clear();
                    in_frag = false;
                }
                _ => {
                    fragment.clear();
                    in_frag = false;
                }
            }
        }
        block_off += LOG_BLOCK_SIZE;
    }
    Ok(())
}

fn parse_write_batch(batch: &[u8], entries: &mut RawEntryMap) {
    if batch.len() < 12 {
        return;
    }
    let base_seq = u64::from_le_bytes([
        batch[0], batch[1], batch[2], batch[3], batch[4], batch[5], batch[6], batch[7],
    ]);
    let count = u32::from_le_bytes([batch[8], batch[9], batch[10], batch[11]]);
    let mut pos = 12usize;
    for idx in 0..count {
        let Some(&kind) = batch.get(pos) else { break };
        pos += 1;
        let Some(klen) = read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok())
        else {
            break;
        };
        let Some(kend) = pos.checked_add(klen).filter(|&e| e <= batch.len()) else {
            break;
        };
        let key = &batch[pos..kend];
        pos = kend;
        let seq = base_seq.saturating_add(u64::from(idx));
        if kind == VALUE_TYPE_DELETION {
            record_entry(entries, key, seq, VALUE_TYPE_DELETION, &[]);
        } else if kind == VALUE_TYPE_VALUE {
            let Some(vlen) = read_varint64(batch, &mut pos).and_then(|v| usize::try_from(v).ok())
            else {
                break;
            };
            let Some(vend) = pos.checked_add(vlen).filter(|&e| e <= batch.len()) else {
                break;
            };
            let val = &batch[pos..vend];
            pos = vend;
            record_entry(entries, key, seq, VALUE_TYPE_VALUE, val);
        } else {
            break;
        }
    }
}

fn snappy_decompress(input: &[u8]) -> Result<Vec<u8>, LevelDbError> {
    let mut pos = 0usize;
    let out_len = usize::try_from(
        read_varint64(input, &mut pos).ok_or(LevelDbError::Corrupt("bad snappy length"))?,
    )
    .map_err(|_| LevelDbError::Corrupt("snappy length overflow"))?;
    if out_len > MAX_SNAPPY_OUTPUT {
        return Err(LevelDbError::Corrupt("snappy output exceeds limit"));
    }
    let mut out = Vec::with_capacity(out_len);
    while pos < input.len() {
        let tag = input[pos];
        pos += 1;
        let (len, offset) = match tag & 0x03 {
            0 => {
                let code = usize::from(tag >> 2);
                let lit_len = if code < 60 {
                    code + 1
                } else {
                    let extra = code - 59;
                    let end = pos
                        .checked_add(extra)
                        .filter(|&e| e <= input.len())
                        .ok_or(LevelDbError::Corrupt("truncated snappy literal len"))?;
                    let mut n = 0usize;
                    for (i, &b) in input[pos..end].iter().enumerate() {
                        n |= usize::from(b) << (i * 8);
                    }
                    pos = end;
                    n.checked_add(1)
                        .ok_or(LevelDbError::Corrupt("snappy lit len overflow"))?
                };
                let end = pos
                    .checked_add(lit_len)
                    .filter(|&e| e <= input.len())
                    .ok_or(LevelDbError::Corrupt("truncated snappy literal"))?;
                if out.len().saturating_add(lit_len) > out_len {
                    return Err(LevelDbError::Corrupt("snappy output overflow"));
                }
                out.extend_from_slice(&input[pos..end]);
                pos = end;
                continue;
            }
            1 => {
                let b = *input
                    .get(pos)
                    .ok_or(LevelDbError::Corrupt("truncated snappy copy1"))?;
                pos += 1;
                (
                    usize::from((tag >> 2) & 0x07) + 4,
                    (usize::from(tag >> 5) << 8) | usize::from(b),
                )
            }
            2 => {
                if pos + 2 > input.len() {
                    return Err(LevelDbError::Corrupt("truncated snappy copy2"));
                }
                let off = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
                pos += 2;
                (usize::from(tag >> 2) + 1, off)
            }
            _ => {
                if pos + 4 > input.len() {
                    return Err(LevelDbError::Corrupt("truncated snappy copy4"));
                }
                let off = u32::from_le_bytes([
                    input[pos],
                    input[pos + 1],
                    input[pos + 2],
                    input[pos + 3],
                ]) as usize;
                pos += 4;
                (usize::from(tag >> 2) + 1, off)
            }
        };
        if offset == 0 || offset > out.len() || out.len().saturating_add(len) > out_len {
            return Err(LevelDbError::Corrupt("invalid snappy back-reference"));
        }
        for _ in 0..len {
            let byte = out[out.len() - offset];
            out.push(byte);
        }
    }
    Ok(out)
}
