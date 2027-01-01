//! Pure-Rust ELF64 static-musl payload auditor (absorbs core verification from build-linux-payload.py).
use crate::{Error, Result, root, tar_zst::sha256_bytes};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT_U8: u8 = 1;
const EV_CURRENT_U32: u32 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;

const FORBIDDEN_ELF_STRINGS: &[&str] = &[
    "libX11.so",
    "libxcb.so",
    "libwayland-client.so",
    "libgtk-3.so",
    "libgtk-4.so",
    "libgdk-3.so",
    "libwebkit2gtk",
    "libcef.so",
    "libGL.so",
    "libEGL.so",
    "libvulkan.so",
    "libasound.so",
    "libpulse.so",
    "ld-linux-x86-64.so",
    "libc.so.6",
];

fn read_u16(bytes: &[u8], off: usize) -> Result<u16> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| Error::Check("ELF offset overflow".into()))?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| Error::Check(format!("truncated ELF at offset {off}")))?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| Error::Check("ELF u16 slice error".into()))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32(bytes: &[u8], off: usize) -> Result<u32> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| Error::Check("ELF offset overflow".into()))?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| Error::Check(format!("truncated ELF at offset {off}")))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| Error::Check("ELF u32 slice error".into()))?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64(bytes: &[u8], off: usize) -> Result<u64> {
    let end = off
        .checked_add(8)
        .ok_or_else(|| Error::Check("ELF offset overflow".into()))?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| Error::Check(format!("truncated ELF at offset {off}")))?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| Error::Check("ELF u64 slice error".into()))?;
    Ok(u64::from_le_bytes(arr))
}

fn checked_range(bytes: &[u8], offset: u64, size: u64, label: &str) -> Result<std::ops::Range<usize>> {
    let start = usize::try_from(offset)
        .map_err(|_| Error::Check(format!("ELF {label} offset exceeds address space")))?;
    let len = usize::try_from(size)
        .map_err(|_| Error::Check(format!("ELF {label} size exceeds address space")))?;
    let end = start
        .checked_add(len)
        .ok_or_else(|| Error::Check(format!("ELF {label} bounds overflow")))?;
    if end > bytes.len() {
        return Err(Error::Check(format!(
            "ELF {label} range {start}..{end} exceeds file length {}",
            bytes.len()
        )));
    }
    Ok(start..end)
}

fn count_dt_needed(bytes: &[u8], offset: u64, filesz: u64) -> Result<usize> {
    let range = checked_range(bytes, offset, filesz, "PT_DYNAMIC")?;
    let mut pos = range.start;
    let mut needed = 0usize;
    while pos + 16 <= range.end {
        let tag = read_u64(bytes, pos)? as i64;
        if tag == DT_NULL {
            break;
        }
        if tag == DT_NEEDED {
            needed += 1;
        }
        pos += 16;
    }
    Ok(needed)
}

pub(super) fn verify_elf_bytes(bytes: &[u8], label: &str) -> Result<Value> {
    if bytes.len() < 64 {
        return Err(Error::Check(format!("{label}: file too short for ELF64 header")));
    }
    if &bytes[0..4] != ELF_MAGIC {
        return Err(Error::Check(format!("{label}: missing \\x7fELF magic")));
    }
    if bytes[4] != ELFCLASS64 {
        return Err(Error::Check(format!("{label}: expected ELF64 class (2), got {}", bytes[4])));
    }
    if bytes[5] != ELFDATA2LSB {
        return Err(Error::Check(format!("{label}: expected little-endian ELF (1), got {}", bytes[5])));
    }
    if bytes[6] != EV_CURRENT_U8 || read_u32(bytes, 20)? != EV_CURRENT_U32 {
        return Err(Error::Check(format!("{label}: unsupported ELF version")));
    }
    let e_type = read_u16(bytes, 16)?;
    let elf_type = match e_type {
        ET_EXEC => "ET_EXEC",
        ET_DYN => "ET_DYN",
        other => return Err(Error::Check(format!("{label}: expected ET_EXEC/ET_DYN, got e_type={other}"))),
    };
    let e_machine = read_u16(bytes, 18)?;
    if e_machine != EM_X86_64 {
        return Err(Error::Check(format!("{label}: expected EM_X86_64 (62), got {e_machine}")));
    }
    let e_phoff = read_u64(bytes, 32)?;
    let e_phentsize = read_u16(bytes, 54)?;
    let e_phnum = read_u16(bytes, 56)?;
    if e_phoff == 0 || e_phentsize < 56 || e_phnum == 0 {
        return Err(Error::Check(format!(
            "{label}: invalid program header table (phoff={e_phoff}, phentsize={e_phentsize}, phnum={e_phnum})"
        )));
    }
    let table_bytes = u64::from(e_phnum)
        .checked_mul(u64::from(e_phentsize))
        .ok_or_else(|| Error::Check(format!("{label}: program header table overflow")))?;
    let ph_table = checked_range(bytes, e_phoff, table_bytes, "program headers")?;

    let mut load_segments = 0usize;
    let mut dt_needed_count = 0usize;
    for idx in 0..usize::from(e_phnum) {
        let base = ph_table.start + idx * usize::from(e_phentsize);
        let p_type = read_u32(bytes, base)?;
        let p_offset = read_u64(bytes, base + 8)?;
        let p_filesz = read_u64(bytes, base + 32)?;
        if p_type == PT_INTERP {
            let interp = checked_range(bytes, p_offset, p_filesz, "PT_INTERP")
                .ok()
                .map(|r| String::from_utf8_lossy(&bytes[r]).trim_end_matches('\0').to_owned())
                .unwrap_or_else(|| "<unreadable>".into());
            return Err(Error::Check(format!(
                "{label}: found dynamic PT_INTERP ({interp}); expected static musl binary"
            )));
        }
        if p_type == PT_LOAD {
            let _ = checked_range(bytes, p_offset, p_filesz, "PT_LOAD")?;
            load_segments += 1;
        } else if p_type == PT_DYNAMIC {
            dt_needed_count += count_dt_needed(bytes, p_offset, p_filesz)?;
        }
    }
    if load_segments == 0 {
        return Err(Error::Check(format!("{label}: missing PT_LOAD segment")));
    }
    if dt_needed_count > 0 {
        return Err(Error::Check(format!(
            "{label}: found {dt_needed_count} DT_NEEDED dynamic library dependencies"
        )));
    }
    for lib in FORBIDDEN_ELF_STRINGS {
        let needle = lib.as_bytes();
        if bytes.windows(needle.len()).any(|w| w == needle) {
            return Err(Error::Check(format!(
                "{label}: forbidden dynamic/GUI library string detected: {lib}"
            )));
        }
    }
    Ok(json!({
        "path": label,
        "size_bytes": bytes.len(),
        "sha256": sha256_bytes(bytes),
        "elf_type": elf_type,
        "machine": "EM_X86_64",
        "phnum": e_phnum,
        "load_segments": load_segments,
        "has_interp": false,
        "dt_needed_count": dt_needed_count,
        "static_musl_verified": true,
    }))
}

pub(super) fn verify_elf(path: &Path) -> Result<Value> {
    let meta = fs::metadata(path).map_err(|e| Error::Check(format!("{}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(Error::Check(format!("ELF payload is not a regular file: {}", path.display())));
    }
    let bytes = fs::read(path)?;
    verify_elf_bytes(&bytes, &path.to_string_lossy())
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let mut elf_path: Option<PathBuf> = None;
    let mut json_output = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(val) = arg.strip_prefix("--verify-elf=") {
            elf_path = Some(PathBuf::from(val));
        } else {
            match arg.as_str() {
                "--verify-elf" => {
                    if let Some(next) = args.get(i + 1)
                        && !next.starts_with('-')
                    {
                        elf_path = Some(PathBuf::from(next));
                        i += 1;
                    }
                }
                "--json" => json_output = true,
                "--help" | "-h" => {
                    println!("usage: cargo xtask linux-payload [--verify-elf [<path>]] [--json]");
                    return Ok(());
                }
                other if !other.starts_with('-') && elf_path.is_none() => {
                    elf_path = Some(PathBuf::from(other));
                }
                other => return Err(Error::Check(format!("unknown linux-payload flag: {other}"))),
            }
        }
        i += 1;
    }
    let target = elf_path.unwrap_or_else(|| root().join("dist/payloads/coop-server-linux-x86_64-musl"));
    let report = verify_elf(&target)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "linux-payload: PASS {} ({}, EM_X86_64, PT_LOAD={}, static musl, {} bytes, sha256={})",
            target.display(),
            report["elf_type"].as_str().unwrap_or_default(),
            report["load_segments"],
            report["size_bytes"],
            report["sha256"].as_str().unwrap_or_default(),
        );
    }
    Ok(())
}
