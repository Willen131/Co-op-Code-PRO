//! Phone grants follow the live thread projection. A filename prefix by
//! itself never proves membership, even if it matches an existing thread.
use super::*;
use crate::MobileFilesService;
use rusqlite::OptionalExtension;

pub(super) fn thread_cwd(
    db: &SqliteKernel,
    files: &MobileFilesService,
    thread: &str,
    attachment: Option<&str>,
) -> Option<String> {
    const LOOKUP: &str = "
        SELECT p.workspace_root, NULLIF(json_extract(t.payload_json,'$.worktreePath'),'')
         FROM orchestration_v2_projection_threads t
         JOIN projection_projects p ON p.project_id=t.project_id
         WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.deleted_at IS NULL
           AND (?2 IS NULL OR EXISTS (
             SELECT 1 FROM orchestration_v2_projection_messages m,
                json_each(m.payload_json,'$.attachments') a
             WHERE m.thread_id=t.thread_id AND json_type(m.payload_json,'$.attachments')='array'
               AND a.type='object'
               AND json_extract(a.value,'$.id')=?2
           ) OR EXISTS (
             SELECT 1 FROM orchestration_v2_projection_turn_items i,
                json_each(i.payload_json,'$.questionAnswer.attachmentsByQuestionId') q,
                json_each(q.value) a
             WHERE i.thread_id=t.thread_id AND i.type='user_input_request'
               AND json_type(i.payload_json,'$.questionAnswer.attachmentsByQuestionId')='object'
               AND q.type='array' AND a.type='object' AND json_extract(a.value,'$.id')=?2
           ))";
    let (project, checkout) = db
        .read(|conn| {
            let mut stmt = conn.prepare_cached(LOOKUP)?;
            Ok(stmt
                .query_row((thread, attachment), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .optional()?)
        })
        .ok()??;
    files.verify_asset_directory(Path::new(&project)).ok()?;
    if let Some(checkout) = checkout {
        files.verify_asset_directory(Path::new(&checkout)).ok()?;
        return Some(checkout);
    }
    Some(project)
}

pub(super) fn allows_attachment(db: &SqliteKernel, files: &MobileFilesService, id: &str) -> bool {
    let Some((owner, _)) = parse_id(id) else {
        return false;
    };
    if owner == "pending" {
        return false;
    }
    if thread_cwd(db, files, owner, Some(id)).is_some() {
        return true;
    }
    // Question uploads use a digest, and older message owners can have a
    // normalized segment. Only inspect IDs here, never scan message payloads.
    let hashed = owner.len() == 32 && owner.bytes().all(|b| b.is_ascii_hexdigit());
    let candidates = db.read(|conn| {
        // If the exact owner exists, a deleted or inaccessible record
        // must not fall through to a different normalized thread.
        if conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1)",
            [owner],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare("SELECT thread_id FROM orchestration_v2_projection_threads")?;
        let mut rows = stmt.query([])?;
        let mut matches = Vec::new();
        while let Some(row) = rows.next()? {
            let thread = row.get::<_, String>(0)?;
            if claim::thread_attachment_segment(&thread).is_ok_and(|s| s == owner)
                || hashed && claim::thread_sha_prefix(&thread) == owner
            {
                matches.push(thread);
                if matches.len() > 1 {
                    return Ok(Vec::new());
                }
            }
        }
        Ok(matches)
    });
    candidates.is_ok_and(|threads| {
        threads
            .iter()
            .any(|thread| thread_cwd(db, files, thread, Some(id)).is_some())
    })
}

pub(super) fn guard_body(
    response: Response,
    access: crate::auth::SessionGuard,
    expiry: u64,
) -> Response {
    use futures_util::{StreamExt, stream};
    use std::time::Duration;

    let expiry = expiry.min(access.session.expires_at.saturating_mul(1000).max(0) as u64);
    let (parts, body) = response.into_parts();
    // Keep the original receiver across the header/body boundary. Revocation
    // must win even if the next chunk is buffered or the reader is stalled.
    let stream = stream::try_unfold(
        (body.into_data_stream(), access),
        move |(mut data, mut access)| async move {
            let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
            if !access.active() || expiry <= now_ms() {
                return Err(denied());
            }
            tokio::select! {
                biased;
                () = access.invalidated() => Err(denied()),
                () = tokio::time::sleep(Duration::from_millis(expiry.saturating_sub(now_ms()))) => Err(denied()),
                chunk = data.next() => {
                    if !access.active() || expiry <= now_ms() {
                        return Err(denied());
                    }
                    Ok(chunk.transpose().map_err(io::Error::other)?.map(|bytes| (bytes, (data, access))))
                }
            }
        },
    );
    Response::from_parts(parts, Body::from_stream(stream))
}
