//! Read the restricted tar layout used by the Google CLI. Archive paths never
//! become filesystem paths. Only the executable is copied, into a fresh file.
use super::*;
use std::{
    collections::HashSet,
    fs::File,
    io::{BufReader, Read, Write},
};

const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const BLOCK: usize = 512;

fn string(bytes: &[u8]) -> Result<&str> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    if bytes[end..].iter().any(|b| *b != 0) {
        return Err(invalid());
    }
    std::str::from_utf8(&bytes[..end]).map_err(|_| invalid())
}

fn octal(bytes: &[u8]) -> Result<u64> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .trim_matches([' ', '\0']);
    if !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(invalid());
    }
    u64::from_str_radix(text, 8).map_err(|_| invalid())
}

fn header(block: &[u8; BLOCK]) -> Result<(&str, u64)> {
    let checksum = block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(*b)
            }
        })
        .sum::<u64>();
    let dir = block[156] == b'5';
    if octal(&block[148..156])? != checksum
        || !matches!(block[156], 0 | b'0' | b'5')
        || block[157..257].iter().any(|b| *b != 0)
        || &block[257..262] != b"ustar"
        || block[345..].iter().any(|b| *b != 0)
    {
        return Err(invalid());
    }
    let size = octal(&block[124..136])?;
    let name = string(&block[..100])?;
    if dir && size != 0 {
        return Err(invalid());
    }
    if dir && name == "./" {
        return Ok((".", 0));
    }
    let name = name.strip_prefix("./").unwrap_or(name);
    let name = if dir {
        name.strip_suffix('/').unwrap_or(name)
    } else {
        name
    };
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        || name.split('/').any(|p| p.is_empty() || p.ends_with('.'))
    {
        return Err(invalid());
    }
    Ok((name, size))
}

pub(super) fn extract(src: &Path, dest: &Path, cancel: &CancellationToken) -> Result<()> {
    let file = File::open(src).map_err(|_| invalid())?;
    let mut gzip = flate2::bufread::GzDecoder::new(BufReader::new(file));
    let mut output = File::create_new(dest).map_err(|_| invalid())?;
    scan(&mut gzip, &mut output, cancel)?;
    // Reject a second member or trailing bytes after the gzip checksum.
    if gzip.into_inner().read(&mut [0]).map_err(|_| invalid())? != 0 {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        output
            .set_permissions(std::fs::Permissions::from_mode(0o700))
            .map_err(|_| invalid())?;
    }
    Ok(())
}

fn scan(reader: &mut impl Read, output: &mut File, cancel: &CancellationToken) -> Result<()> {
    let mut seen = HashSet::new();
    let mut found = false;
    let mut remaining = MAX_BYTES;
    let mut buf = [0u8; 65536];
    for _ in 0..=10000 {
        if cancel.is_cancelled() {
            return Err(invalid());
        }
        let mut block = [0u8; BLOCK];
        reader.read_exact(&mut block).map_err(|_| invalid())?;
        if block == [0; BLOCK] {
            let mut padding = 0;
            loop {
                let n = reader.read(&mut buf).map_err(|_| invalid())?;
                if n == 0 {
                    break;
                }
                padding += n;
                if padding > 1024 * 1024 || buf[..n].iter().any(|b| *b != 0) {
                    return Err(invalid());
                }
            }
            return if found && padding >= BLOCK && padding.is_multiple_of(BLOCK) {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        let (name, size) = header(&block)?;
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(invalid());
        }
        remaining = remaining.checked_sub(size).ok_or_else(invalid)?;
        let copy = name == "antigravity";
        if copy {
            if size == 0 {
                return Err(invalid());
            }
            found = true;
        }
        let mut left = size;
        while left > 0 {
            if cancel.is_cancelled() {
                return Err(invalid());
            }
            let n = left.min(buf.len() as u64) as usize;
            reader.read_exact(&mut buf[..n]).map_err(|_| invalid())?;
            if copy {
                output.write_all(&buf[..n]).map_err(|_| invalid())?;
            }
            left -= n as u64;
        }
        let padding = (BLOCK - size as usize % BLOCK) % BLOCK;
        reader
            .read_exact(&mut buf[..padding])
            .map_err(|_| invalid())?;
        if buf[..padding].iter().any(|b| *b != 0) {
            return Err(invalid());
        }
    }
    Err(invalid())
}
