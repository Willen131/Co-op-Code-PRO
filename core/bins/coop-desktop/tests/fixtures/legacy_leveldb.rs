//! Synthetic Chromium localStorage records for the desktop upgrade tests.

fn push_varint(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

pub(super) fn encode_ls_key(origin: &str, key: &str, utf16: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(b'_');
    out.extend_from_slice(origin.as_bytes());
    out.push(0);
    if utf16 {
        out.push(0);
        for u in key.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
    } else {
        out.push(1);
        out.extend_from_slice(key.as_bytes());
    }
    out
}

pub(super) fn encode_ls_val(val: &str, utf16: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if utf16 {
        out.push(0);
        for u in val.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
    } else {
        out.push(1);
        out.extend_from_slice(val.as_bytes());
    }
    out
}

fn build_block(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut b = Vec::new();
    let mut prev: Vec<u8> = Vec::new();
    for (k, v) in entries {
        let shared = prev
            .iter()
            .zip(k.iter())
            .take_while(|(a, b)| a == b)
            .count();
        push_varint(&mut b, shared as u64);
        push_varint(&mut b, (k.len() - shared) as u64);
        push_varint(&mut b, v.len() as u64);
        b.extend_from_slice(&k[shared..]);
        b.extend_from_slice(v);
        prev = k.clone();
    }
    b.extend_from_slice(&0u32.to_le_bytes()); // restart[0] = 0
    b.extend_from_slice(&1u32.to_le_bytes()); // num_restarts = 1
    b
}

pub(super) fn build_sstable(mut items: Vec<(Vec<u8>, u64, u8, Vec<u8>)>) -> Vec<u8> {
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let kv: Vec<(Vec<u8>, Vec<u8>)> = items
        .into_iter()
        .map(|(ukey, seq, kind, val)| {
            let mut ikey = ukey;
            let tag = (seq << 8) | u64::from(kind);
            ikey.extend_from_slice(&tag.to_le_bytes());
            (ikey, val)
        })
        .collect();
    let data_block = build_block(&kv);
    let mut out = Vec::new();
    out.extend_from_slice(&data_block);
    out.push(0); // uncompressed
    out.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
    let idx_off = out.len();
    let mut handle = Vec::new();
    push_varint(&mut handle, 0);
    push_varint(&mut handle, data_block.len() as u64);
    let index_block = build_block(&[(b"~".to_vec(), handle)]);
    out.extend_from_slice(&index_block);
    out.push(0);
    out.extend_from_slice(&0u32.to_le_bytes());
    let mut footer = Vec::new();
    push_varint(&mut footer, out.len() as u64); // metaindex placeholder
    push_varint(&mut footer, 0);
    push_varint(&mut footer, idx_off as u64);
    push_varint(&mut footer, index_block.len() as u64);
    footer.resize(40, 0);
    footer.extend_from_slice(&0xdb47_7524_8b80_fb57_u64.to_le_bytes());
    out.extend_from_slice(&footer);
    out
}

pub(super) fn build_log_batch(seq: u64, ops: &[(u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut batch = Vec::new();
    batch.extend_from_slice(&seq.to_le_bytes());
    batch.extend_from_slice(&(ops.len() as u32).to_le_bytes());
    for (kind, k, v) in ops {
        batch.push(*kind);
        push_varint(&mut batch, k.len() as u64);
        batch.extend_from_slice(k);
        if *kind == 1 {
            push_varint(&mut batch, v.len() as u64);
            batch.extend_from_slice(v);
        }
    }
    let mut frame = Vec::new();
    frame.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
    frame.extend_from_slice(&(batch.len() as u16).to_le_bytes());
    frame.push(1); // Full record
    frame.extend_from_slice(&batch);
    frame
}
