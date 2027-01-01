//! Local project transfer and attachment persistence are scoped to this environment.
use super::*;
use crate::{
    agent_sessions::{checked, path_key, plain_disk_path},
    ws_rpc_terminal::TerminalRpcHandler,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::CommandEnvelope;
use coop_sqlite::SqliteError;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

#[cfg(test)]
#[path = "projects_transfer_tests.rs"]
mod tests;

fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn storage(_: impl std::fmt::Display) -> GatewayError {
    GatewayError::Internal {
        reason: "Local storage operation failed".into(),
    }
}
fn folder_key(path: &Path) -> String {
    crate::workspace_roots::canonical_key(path).unwrap_or_else(|| path_key(plain_disk_path(path)))
}
pub(crate) fn owned_dir(path: &Path) -> bool {
    checked(plain_disk_path(path)).is_ok_and(|m| m.is_some_and(|m| m.is_dir()))
        && path
            .canonicalize()
            .is_ok_and(|p| folder_key(&p) == folder_key(path))
}
fn uses(root: &Path, value: &str) -> bool {
    crate::workspace_roots::path_within(Path::new(value), root)
}

fn image_id(thread: &str, key: &str) -> Result<String, GatewayError> {
    let mut segment = String::new();
    for c in thread.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '_' && !segment.is_empty() {
            segment.push(c);
        } else if !segment.is_empty() && !segment.ends_with('-') {
            segment.push('-');
        }
        if segment.len() == 80 {
            break;
        }
    }
    let mut segment = segment.trim_end_matches(['-', '_']);
    if segment.is_empty() {
        return Err(bad("Invalid attachment owner"));
    }
    if segment == "pending" {
        segment = "_pending";
    }
    let hash = format!("{:x}", Sha256::digest(json!([thread, key]).to_string()));
    Ok(format!(
        "{segment}-{}-{}-{}-{}-{}",
        &hash[..8],
        &hash[8..12],
        &hash[12..16],
        &hash[16..20],
        &hash[20..32]
    ))
}

fn image_data(item: &Value) -> Result<(Vec<u8>, &'static str), GatewayError> {
    let invalid = || bad("Invalid base64 image, MIME type or byte count");
    let mime = required_str(item, "mimeType")?.to_ascii_lowercase();
    let ext = match mime.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/tiff" => "tiff",
        _ => return Err(invalid()),
    };
    let size = item["sizeBytes"]
        .as_u64()
        .filter(|n| *n <= 10 * 1024 * 1024)
        .ok_or_else(invalid)?;
    if item["type"] != "image" || required_str(item, "name")?.encode_utf16().count() > 255 {
        return Err(invalid());
    }
    let (head, body) = item["dataUrl"]
        .as_str()
        .filter(|s| s.len() <= 14 * 1024 * 1024)
        .and_then(|s| s.trim().split_once(','))
        .ok_or_else(invalid)?;
    let mut tokens = head.split(';').map(str::trim).filter(|s| !s.is_empty());
    if !tokens
        .next()
        .is_some_and(|v| v.eq_ignore_ascii_case(&format!("data:{mime}")))
        || !tokens
            .next_back()
            .is_some_and(|v| v.eq_ignore_ascii_case("base64"))
    {
        return Err(invalid());
    }
    let data = body
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect::<Vec<_>>();
    let bytes = STANDARD.decode(data).map_err(|_| invalid())?;
    if bytes.len() as u64 != size || bytes.is_empty() {
        return Err(invalid());
    }
    Ok((bytes, ext))
}

pub(super) fn scratch_suffix(tid: &str) -> String {
    tid.to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

pub(super) fn generated(name: &str, tid: &str) -> bool {
    let suffix = scratch_suffix(tid);
    !suffix.is_empty()
        && (name.ends_with(&format!("-{}", &suffix[suffix.len().saturating_sub(8)..]))
            || name.ends_with(&format!("-{suffix}"))
            || name.rsplit_once('-').is_some_and(|(base, token)| {
                base.ends_with(&format!("-{suffix}"))
                    && token.len() == 8
                    && token.bytes().all(|b| b.is_ascii_hexdigit())
            }))
}

impl ShellStore {
    pub(crate) fn import_transcript(&self, id: &str, fields: Value) -> Result<bool, GatewayError> {
        let _serial = self.mutations.lock();
        self.transfer_command("agent-session.import", id, fields)
            .map(|result| !result.events.is_empty())
    }
    pub(crate) fn persist_images(&self, p: &Value) -> Result<Value, GatewayError> {
        let tid = required_str(p, "threadId")?;
        let mid = required_str(p, "messageId")?;
        let images = p["attachments"]
            .as_array()
            .filter(|a| a.len() <= 100)
            .ok_or_else(|| bad("Invalid attachments"))?;
        let mut prepared = Vec::new();
        let mut total = 0;
        for (i, item) in images.iter().enumerate() {
            let (bytes, ext) = image_data(item)?;
            total += bytes.len();
            if total > 80 * 1024 * 1024 {
                return Err(bad("Image batch too large"));
            }
            let id = image_id(&tid, &format!("{mid}:{i}:{:x}", Sha256::digest(&bytes)))?;
            let descriptor = json!({"type":"image","id":id,"name":item["name"],"mimeType":item["mimeType"],"sizeBytes":bytes.len()});
            prepared.push((format!("{id}.{ext}"), bytes, descriptor));
        }
        let root = plain_disk_path(&self.home_dir).join("userdata/attachments");
        checked(&root).map_err(storage)?;
        fs::create_dir_all(&root).map_err(storage)?;
        if !owned_dir(&root) {
            return Err(bad("Unsafe attachment directory"));
        }
        let mut result = Vec::new();
        for (name, bytes, descriptor) in prepared {
            let path = root.join(name);
            let temp = root.join(format!("{}.part", random_hex(24)));
            let mut file = coop_process_guard::create_private_file(&temp).map_err(storage)?;
            let written = file.write_all(&bytes).and_then(|_| file.sync_all());
            drop(file);
            let saved = written.and_then(|_| fs::hard_link(&temp, &path));
            let _ = fs::remove_file(&temp);
            if let Err(err) = saved
                && (err.kind() != std::io::ErrorKind::AlreadyExists
                    || !checked(&path).is_ok_and(|m| {
                        m.is_some_and(|m| m.is_file() && m.len() == bytes.len() as u64)
                    })
                    || fs::read(&path).map_err(storage)? != bytes)
            {
                return Err(storage(err));
            }
            result.push(descriptor);
        }
        Ok(json!({"attachments":result}))
    }

    fn transfer_command(
        &self,
        kind: &str,
        tid: &str,
        fields: Value,
    ) -> Result<coop_server_runtime::event_sink::CommitCommandResult, GatewayError> {
        let cmd = CommandEnvelope {
            command_id: if kind == "agent-session.import" {
                format!("{kind}:{:x}", Sha256::digest(tid.as_bytes()))
            } else {
                format!("{kind}:{}", random_hex(16))
            },
            thread_id: tid.into(),
            command: OrchestrationCommand {
                command_type: kind.into(),
                fields: serde_json::from_value(fields).map_err(storage)?,
            },
            occurred_at: format_unix_secs_rfc3339(unix_now_secs()),
            existing_receipt: None,
            max_runtime_mode_ceiling: None,
            parent_read_only: false,
        };
        let result = self.sink.decide_and_commit(cmd).map_err(|e| match e {
            SqliteError::WriteRejected { reason } => bad(&reason),
            e => storage(e),
        })?;
        if !result.events.is_empty() {
            if kind == "thread.project.adopt-folder" {
                self.seq
                    .fetch_max(result.result_sequence.as_i64() as u64, Ordering::AcqRel);
                let _ = self.events_tx.send(json!({"kind":"snapshot-required"}));
            } else {
                self.publish_thread_commit(&result, tid.to_string(), kind == "scratch.delete");
            }
            self.after_commit(&result);
        }
        Ok(result)
    }

    fn scratch_root(&self) -> Result<PathBuf, GatewayError> {
        crate::workspace_roots::resolve_scratch_root(&self.home_dir)
            .ok_or_else(|| bad("Scratch workspace is disabled inside a Git repository"))
    }

    fn scratch_location(
        &self,
        id: &str,
        scratch: &Path,
    ) -> Result<(String, String, String, Value), GatewayError> {
        let (project,root,title,raw)=self.sqlite.read(|db|Ok(db.query_row(
            "SELECT t.project_id,p.workspace_root,t.title,t.payload_json FROM orchestration_v2_projection_threads t
             JOIN projection_projects p ON p.project_id=t.project_id WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL",
             [id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?))).optional()?))
             .map_err(storage)?.ok_or_else(||bad("Thread or project not found"))?;
        let t: Value = serde_json::from_str(&raw).map_err(storage)?;
        let folder = t["worktreePath"].as_str().unwrap_or(&root).to_owned();
        let path = Path::new(&folder);
        if !owned_dir(path)
            || !path
                .parent()
                .is_some_and(|p| crate::workspace_roots::same_path(p, scratch))
            || (!crate::workspace_roots::same_path(Path::new(&root), scratch)
                && !crate::workspace_roots::same_path(Path::new(&root), path))
        {
            return Err(bad("Expected a dedicated scratch folder"));
        }
        Ok((project, folder, title, t))
    }

    pub(crate) fn promote_scratch(&self, p: &Value) -> Result<Value, GatewayError> {
        self.promote_scratch_at(p, &self.scratch_root()?)
    }

    fn promote_scratch_at(&self, p: &Value, scratch: &Path) -> Result<Value, GatewayError> {
        let tid = required_str(p, "threadId")?;
        let _scratch = self.scratch_transfers.lock();
        let (project, folder, title, _) = self.scratch_location(&tid, scratch)?;
        let _serial = self.mutations.lock();
        let existing_projects: Vec<(String, String)> = self
            .sqlite
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT project_id, workspace_root FROM projection_projects WHERE deleted_at IS NULL",
                )?;
                Ok(stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .map_err(storage)?;
        let target = existing_projects
            .into_iter()
            .find(|(_, root)| {
                crate::workspace_roots::same_path(Path::new(root), Path::new(&folder))
            })
            .map(|(id, _)| id)
            .unwrap_or_else(|| format!("proj_{}", random_hex(16)));
        self.transfer_command(
            "thread.project.adopt-folder",
            &tid,
            json!({"folder":folder,"source":project,"target":target,"title":title,
            "scratch":plain_disk_path(&self.home_dir).join("scratch")}),
        )?;
        Ok(json!({"projectId":target}))
    }

    pub(crate) fn delete_with_scratch(
        &self,
        p: &Value,
        terminals: &TerminalRpcHandler,
    ) -> Result<Value, GatewayError> {
        self.delete_scratch_at(p, terminals, &self.scratch_root()?)
    }

    fn delete_scratch_at(
        &self,
        p: &Value,
        terminals: &TerminalRpcHandler,
        scratch: &Path,
    ) -> Result<Value, GatewayError> {
        use coop_server_runtime::coop_sandbox::cleanup::{
            RemovalRetryPolicy, remove_dir_with_retry,
        };
        let tid = required_str(p, "threadId")?;
        let transfer = self.scratch_transfers.lock();
        let (project, folder, _, t) = self.scratch_location(&tid, scratch)?;
        let path = Path::new(&folder);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let req_matches = p["worktreePath"]
            .as_str()
            .is_some_and(|w| crate::workspace_roots::same_path(Path::new(w), path));
        let thr_matches = t["worktreePath"]
            .as_str()
            .is_some_and(|w| crate::workspace_roots::same_path(Path::new(w), path));
        if !generated(name, &tid)
            || !req_matches
            || !thr_matches
            || !t["branch"].is_null()
            || !t["lineage"]["parentThreadId"].is_null()
        {
            return Err(bad("Folder ownership or thread activity prevents deletion"));
        }
        // Legacy folder deletion omitted the selection and cascaded. New clients
        // send an explicit empty list when the owner keeps delegated threads.
        let mut fields = json!({
            "folder": folder,
            "source": project,
            "scratch": plain_disk_path(&self.home_dir).join("scratch"),
        });
        if let Some(ids) = p.get("delegatedThreadIds") {
            fields["delegatedThreadIds"] = ids.clone();
        }
        let result = {
            let _serial = self.mutations.lock();
            self.transfer_command("scratch.delete", &tid, fields)?
        };
        let deleted_ids: Vec<_> = result
            .events
            .iter()
            .filter(|row| row.event.event_type == "thread.deleted")
            .map(|row| row.event.base.thread_id.clone())
            .collect();
        if !deleted_ids.contains(&tid) {
            return Err(bad("Scratch thread was not deleted"));
        }
        // Phase 2: Close terminals, re-verify no other owner uses the folder, then safely unlink & remove.
        for id in &deleted_ids {
            terminals.close_for_thread(id);
        }
        let busy = || {
            json!({"folderCleanupError":
            "The thread was deleted but the scratch folder is still in use or cannot be safely removed."})
        };
        let references = self.scratch_references(&deleted_ids)?;
        let target = scratch.join(format!(".coop-delete-{}", random_hex(16)));
        if terminals.workspace_in_use(&tid, path)
            || references.iter().any(|v| uses(path, v))
            || !owned_dir(path)
            || !matches!(target.try_exists(), Ok(false))
        {
            return Ok(busy());
        }
        {
            // A launch or project mutation can claim this path while terminals
            // close. Serialize only the final ownership check and atomic detach.
            let _serial = self.mutations.lock();
            if references != self.scratch_references(&deleted_ids)?
                || fs::rename(path, &target).is_err()
            {
                return Ok(busy());
            }
        }
        drop(transfer);
        // A new launch can now reuse the original name. Never sweep that path.
        let removed = owned_dir(&target)
            && matches!(
                crate::workspace_roots::block_on_runtime(async move {
                    remove_dir_with_retry(&target, RemovalRetryPolicy::default()).await
                }),
                Ok(Ok(()))
            );
        Ok(json!({"folderCleanupError": (!removed).then_some(
            "The thread was deleted but the scratch folder could not be safely removed."
        )}))
    }

    fn scratch_references(
        &self,
        deleted_ids: &[String],
    ) -> Result<std::collections::BTreeSet<String>, GatewayError> {
        let excluded = json!(deleted_ids).to_string();
        let other_paths = self
            .sqlite
            .read(|db| {
                let mut stmt = db.prepare(
                    "SELECT workspace_root FROM projection_projects WHERE deleted_at IS NULL \
                     UNION SELECT json_extract(payload_json,'$.worktreePath') \
                       FROM orchestration_v2_projection_threads \
                       WHERE deleted_at IS NULL AND thread_id NOT IN (SELECT value FROM json_each(?1) WHERE type='text') \
                     UNION SELECT json_extract(payload_json,'$.cwd') \
                       FROM orchestration_v2_projection_provider_sessions \
                       WHERE status!='stopped' AND thread_id NOT IN (SELECT value FROM json_each(?1) WHERE type='text')",
                )?;
                Ok(stmt
                    .query_map([excluded], |r| r.get::<_, Option<String>>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .map_err(storage)?;
        Ok(other_paths.into_iter().flatten().collect())
    }
}
