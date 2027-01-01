//! Simulate the ordered batch and capture its disk preconditions before applying any changes.
use super::*;

fn norm_key(rel: &str) -> String {
    if cfg!(windows) {
        rel.to_ascii_lowercase()
    } else {
        rel.to_owned()
    }
}

fn resolve_path(root: &Path, raw: &str) -> Result<(PathBuf, String), McpError> {
    let abs = tools_workspace::workspace_access::edit_path(root, raw)?;
    let parts = abs
        .strip_prefix(root)
        .map_err(|_| direct::denied())?
        .components()
        .map(|c| {
            c.as_os_str()
                .to_str()
                .ok_or_else(|| error("Non-UTF-8 path"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if parts.is_empty() {
        return Err(error("`path` is required"));
    }
    let relative = parts.join("/");
    Ok((abs, relative))
}

pub(super) fn symlink_err() -> McpError {
    McpError::Forbidden {
        reason: "Symlinks and reparse points are not followed.".into(),
    }
}

#[derive(Clone)]
enum VContent {
    Bytes(Vec<u8>),
    OnDisk { origin: PathBuf, len: u64 },
}

struct Vfs<'a> {
    root: &'a Path,
    files: HashMap<String, Option<VContent>>,
}

impl<'a> Vfs<'a> {
    // Push segments individually so Win32 `\\?\` verbatim roots keep native separators.
    fn check_ancestors(&self, rel: &str) -> Result<(), McpError> {
        let (mut cur, mut acc) = (self.root.to_path_buf(), String::new());
        let mut segs = rel.split('/').peekable();
        while let Some(seg) = segs.next() {
            if segs.peek().is_none() {
                break;
            }
            cur.push(seg);
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            match self.files.get(&norm_key(&acc)) {
                Some(Some(_)) => return Err(error(format!("Parent `{acc}` is a file"))),
                Some(None) => {}
                None => match fs::symlink_metadata(&cur) {
                    Ok(m) if is_reparse_or_symlink(&m) => return Err(symlink_err()),
                    Ok(m) if !m.is_dir() => {
                        return Err(error(format!("Parent `{acc}` is not a directory")));
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(error(e)),
                },
            }
        }
        Ok(())
    }

    fn check_no_children(&self, key: &str, rel: &str) -> Result<(), McpError> {
        let prefix = format!("{key}/");
        if self
            .files
            .iter()
            .any(|(k, v)| v.is_some() && k.starts_with(&prefix))
        {
            return Err(error(format!(
                "Path `{rel}` conflicts with a child file in this batch"
            )));
        }
        Ok(())
    }

    fn probe(&mut self, abs: &Path, rel: &str) -> Result<String, McpError> {
        let key = norm_key(rel);
        if !self.files.contains_key(&key) {
            let state = match fs::symlink_metadata(abs) {
                Ok(m) if is_reparse_or_symlink(&m) => return Err(symlink_err()),
                Ok(m) if !m.is_file() => {
                    return Err(error(format!("`{rel}` is not a regular file")));
                }
                Ok(m) => Some(VContent::OnDisk {
                    origin: abs.to_path_buf(),
                    len: m.len(),
                }),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(error(e)),
            };
            self.files.insert(key.clone(), state);
        }
        Ok(key)
    }

    fn load_bytes(&mut self, key: &str, max_bytes: u64, rel: &str) -> Result<Vec<u8>, McpError> {
        let Some(Some(slot)) = self.files.get_mut(key) else {
            return Err(error(format!("File `{rel}` does not exist")));
        };
        let too_large = || error(format!("`{rel}` exceeds maximum supported file size"));
        let bytes = match slot {
            VContent::Bytes(bytes) => return Ok(bytes.clone()),
            VContent::OnDisk { origin, len } => {
                if *len > max_bytes {
                    return Err(too_large());
                }
                let bytes = edit_transaction::read_source(origin, max_bytes)?;
                if bytes.len() as u64 > max_bytes {
                    return Err(too_large());
                }
                bytes
            }
        };
        *slot = VContent::Bytes(bytes.clone());
        Ok(bytes)
    }
}

pub(super) enum DiskOp {
    Write {
        abs: PathBuf,
        new_bytes: Vec<u8>,
        prev: Option<Vec<u8>>,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    Delete {
        abs: PathBuf,
        prev: Vec<u8>,
    },
}

fn apply_patches(
    idx: usize,
    rel: &str,
    old: &str,
    patches: &[PatchSpec],
) -> Result<(String, usize), McpError> {
    let (mut cur, mut total) = (old.to_owned(), 0usize);
    let too_large = || error(format!("Op {idx}: patched `{rel}` exceeds 2 MiB limit"));
    for (pidx, p) in patches.iter().enumerate() {
        let count = cur.matches(p.old_text.as_str()).count();
        if count == 0 {
            return Err(error(format!(
                "Op {idx} patch {pidx}: `oldText` not found in `{rel}`"
            )));
        }
        if count > 1 && !p.replace_all {
            return Err(error(format!(
                "Op {idx} patch {pidx}: `oldText` matched {count} times in `{rel}`"
            )));
        }
        let projected = cur
            .len()
            .saturating_sub(count.saturating_mul(p.old_text.len()))
            .saturating_add(count.saturating_mul(p.new_text.len()));
        if projected > MAX_FILE_BYTES {
            return Err(too_large());
        }
        cur = if p.replace_all {
            cur.replace(p.old_text.as_str(), p.new_text.as_str())
        } else {
            cur.replacen(p.old_text.as_str(), p.new_text.as_str(), 1)
        };
        total = total.saturating_add(count);
    }
    if cur.len() > MAX_FILE_BYTES {
        return Err(too_large());
    }
    Ok((cur, total))
}

pub(super) fn plan_batch(root: &Path, ops: &[ParsedOp]) -> Result<Vec<PlannedStep>, McpError> {
    let mut vfs = Vfs {
        root,
        files: HashMap::new(),
    };
    let mut steps = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().enumerate() {
        let (abs, rel) = resolve_path(root, &op.path)?;
        let step = match &op.kind {
            OpKind::Write(content) => {
                vfs.check_ancestors(&rel)?;
                let key = vfs.probe(&abs, &rel)?;
                vfs.check_no_children(&key, &rel)?;
                let prev = match vfs.files.get(&key) {
                    Some(Some(_)) => Some(vfs.load_bytes(&key, MAX_BACKUP_BYTES, &rel)?),
                    _ => None,
                };
                let new_bytes = content.as_bytes().to_vec();
                vfs.files
                    .insert(key, Some(VContent::Bytes(new_bytes.clone())));
                let action = if prev.is_some() { "update" } else { "add" };
                let (card, summary) = build_text_card(
                    "write",
                    action,
                    &rel,
                    prev.as_deref(),
                    Some(content.as_str()),
                    None,
                );
                (
                    DiskOp::Write {
                        abs,
                        new_bytes,
                        prev,
                    },
                    card,
                    summary,
                    None,
                )
            }
            OpKind::Patch(patches) => {
                let key = vfs.probe(&abs, &rel)?;
                let old_bytes = vfs.load_bytes(&key, MAX_READ_BYTES, &rel)?;
                let old_text = String::from_utf8(old_bytes.clone())
                    .map_err(|_| error(format!("Op {idx}: cannot patch non-UTF-8 `{rel}`")))?;
                let (new_text, reps) = apply_patches(idx, &rel, &old_text, patches)?;
                let new_bytes = new_text.as_bytes().to_vec();
                vfs.files
                    .insert(key, Some(VContent::Bytes(new_bytes.clone())));
                let (card, summary) = build_text_card(
                    "patch",
                    "update",
                    &rel,
                    Some(old_bytes.as_slice()),
                    Some(new_text.as_str()),
                    Some(reps),
                );
                (
                    DiskOp::Write {
                        abs,
                        new_bytes,
                        prev: Some(old_bytes),
                    },
                    card,
                    summary,
                    None,
                )
            }
            OpKind::Move(to) => {
                let (dst_abs, dst_rel) = resolve_path(root, to)?;
                if rel == dst_rel {
                    return Err(error(format!(
                        "Op {idx}: source and destination are identical"
                    )));
                }
                let src_key = vfs.probe(&abs, &rel)?;
                let Some(Some(src_content)) = vfs.files.get(&src_key).cloned() else {
                    return Err(error(format!("Op {idx}: source `{rel}` does not exist")));
                };
                let src_digest = match &src_content {
                    VContent::Bytes(bytes) => (bytes.len() as u64, Sha256::digest(bytes).into()),
                    VContent::OnDisk { origin, .. } => hash_file(origin)?,
                };
                if src_key != norm_key(&dst_rel) {
                    vfs.check_ancestors(&dst_rel)?;
                    let dst_key = vfs.probe(&dst_abs, &dst_rel)?;
                    vfs.check_no_children(&dst_key, &dst_rel)?;
                    if !matches!(vfs.files.get(&dst_key), Some(None)) {
                        return Err(error(format!(
                            "Op {idx}: target `{dst_rel}` already exists"
                        )));
                    }
                    vfs.files.insert(src_key, None);
                    vfs.files.insert(dst_key, Some(src_content));
                }
                let (card, summary) = build_move_card(&rel, &dst_rel);
                (
                    DiskOp::Move {
                        from: abs,
                        to: dst_abs,
                    },
                    card,
                    summary,
                    Some(src_digest),
                )
            }
            OpKind::Delete => {
                let key = vfs.probe(&abs, &rel)?;
                let old_bytes = vfs.load_bytes(&key, MAX_BACKUP_BYTES, &rel)?;
                vfs.files.insert(key, None);
                let (card, summary) = build_text_card(
                    "delete",
                    "delete",
                    &rel,
                    Some(old_bytes.as_slice()),
                    None,
                    None,
                );
                (
                    DiskOp::Delete {
                        abs,
                        prev: old_bytes,
                    },
                    card,
                    summary,
                    None,
                )
            }
        };
        steps.push(step);
    }
    Ok(steps)
}
