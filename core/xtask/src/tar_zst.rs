//! Deterministic GNU tar + Zstd archive writer and SHA-256 helpers.
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{Cursor, Read},
    path::Path,
};

pub(super) struct TarEntry {
    pub(super) arcname: String,
    pub(super) data: Vec<u8>,
    pub(super) mode: u32,
}

pub(super) fn normalize_rel_path(rel_path: &str) -> Result<String> {
    let posix = rel_path.replace('\\', "/");
    let trimmed = posix.trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty()
        || parts.iter().any(|p| matches!(*p, "." | ".."))
        || posix.contains(':')
    {
        return Err(Error::Check(format!(
            "invalid relative archive path: {rel_path:?}"
        )));
    }
    Ok(parts.join("/"))
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(super) fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let (pairs, rem) = text.as_bytes().as_chunks::<2>();
    if !rem.is_empty() {
        return Err(Error::Check("odd-length hex string".into()));
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[hi_b, lo_b] in pairs {
        out.push((hex_nibble(hi_b)? << 4) | hex_nibble(lo_b)?);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Error::Check(format!("invalid hex byte: 0x{b:02x}"))),
    }
}

pub(super) fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

pub(super) fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex_encode(&hasher.finalize()), total))
}

pub(super) fn write_tar_zst(
    entries: &[TarEntry],
    out_path: &Path,
    zstd_level: i32,
) -> Result<(String, u64)> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut seen = BTreeSet::new();
    for entry in entries {
        let arcname = normalize_rel_path(&entry.arcname)?;
        let fold = arcname.to_ascii_lowercase();
        if !seen.insert(fold) {
            return Err(Error::Check(format!("duplicate archive path: {arcname}")));
        }
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(entry.data.len() as u64);
        header.set_mode(entry.mode);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("")?;
        header.set_groupname("")?;
        header.set_device_major(0)?;
        header.set_device_minor(0)?;
        builder.append_data(&mut header, &arcname, Cursor::new(&entry.data))?;
    }
    let tar_bytes = builder.into_inner()?;
    let compressed = zstd::stream::encode_all(Cursor::new(&tar_bytes), zstd_level)?;
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_path, &compressed)?;
    Ok((sha256_bytes(&compressed), compressed.len() as u64))
}
