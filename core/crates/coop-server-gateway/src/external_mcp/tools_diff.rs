//! Page the unified diff of completed checkpoints
//! Only server-owned checkpoint references reach Git
use super::*;
use crate::checkpoint_diff;
const DEFAULT_DIFF_MAX_BYTES: usize = 12_288;
const MAX_DIFF_PAGE_BYTES: usize = 20_480;
const MAX_DIFF_FILES: usize = 100;
const DIFF_TRUNCATED_MARKER: &str = "\n\n[truncated]";

pub(super) async fn thread_diff(ctx: &Arc<ExternalMcpContext>, args: Value) -> ResultValue {
    let ctx = Arc::clone(ctx);
    tokio::task::spawn_blocking(move || diff_page(&ctx, args))
        .await
        .map_err(error)?
}

fn diff_page(ctx: &ExternalMcpContext, args: Value) -> ResultValue {
    let thread_id = required_id(&args, "threadId")?;
    let path_filter = optional_path(&args, "path")?.map(|path| normalize_diff_path(&path));
    let max_bytes = optional_u64(&args, "maxBytes")?
        .map_or(DEFAULT_DIFF_MAX_BYTES, |n| {
            usize::try_from(n).unwrap_or(usize::MAX)
        })
        .clamp(1, MAX_DIFF_PAGE_BYTES);
    let offset =
        optional_u64(&args, "offset")?.map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
    // Validate project root & worktree allowlist and inspect completed checkpoints.
    thread(ctx, &thread_id)?;
    // A bounded history page can omit a previous completed turn.
    let to_turn_count = ctx
        .shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
        "SELECT COALESCE(MAX(c.app_run_ordinal),0) FROM orchestration_v2_projection_checkpoints c
         JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id AND r.run_id=c.run_id
         WHERE c.thread_id=?1 AND c.status='ready' AND (r.status='completed'
             OR (r.status='failed' AND r.run_id GLOB 'direct-run:*'))",
         [&thread_id],|r| r.get::<_,u64>(0))?)
        })
        .map_err(error)?;
    let sqlite = Arc::clone(ctx.shell.sqlite());
    let payload = json!({ "threadId": &thread_id, "toTurnCount": to_turn_count });
    let diff_res = checkpoint_diff::dispatch("orchestration.getFullThreadDiff", &payload, &sqlite)
        .map_err(error)?;
    let raw_diff = diff_res["diff"].as_str().unwrap_or("");
    let (sections, source_truncated) = parse_diff_sections(raw_diff);
    let selected: Vec<_> = sections
        .iter()
        .filter(|s| visible_path(&s.path) && s.old_path.as_deref().is_none_or(visible_path))
        .filter(|s| {
            path_filter
                .as_ref()
                .is_none_or(|p| s.path == *p || s.old_path.as_ref() == Some(p))
        })
        .collect();
    let mut files: Vec<Value> = selected
        .iter()
        .take(MAX_DIFF_FILES)
        .map(|s| {
            let mut row = json!({
                "path": s.path, "status": s.status, "additions": s.additions,
                "deletions": s.deletions, "bytes": s.text.len(), "binary": s.binary
            });
            if let Some(old) = &s.old_path {
                row["oldPath"] = json!(old);
            }
            row
        })
        .collect();
    while serde_json::to_vec(&files)?.len() > 7000 {
        files.truncate(files.len() / 2);
    }
    let matched = path_filter.is_none() || !selected.is_empty();
    let filtered: String = selected.iter().map(|s| s.text).collect();
    let target = filtered.as_str();
    let mut page_size = max_bytes;
    let (page, actual_offset, next_offset, has_more) = loop {
        let page = paginate_utf8(target, offset, page_size);
        if serde_json::to_vec(page.0)?.len() <= 21_000 {
            break page;
        }
        page_size /= 2;
    };
    Ok(json!({
        "threadId": &thread_id, "fromTurnCount": 0, "toTurnCount": to_turn_count,
        "path": path_filter, "matched": matched,
        "files": files, "filesTotal": selected.len(),
        "diff": page, "offset": actual_offset, "maxBytes": max_bytes,
        "totalBytes": target.len(), "nextOffset": next_offset,
        "hasMore": has_more, "sourceTruncated": source_truncated
    }))
}

fn visible_path(path: &str) -> bool {
    path.split(['/', '\\']).all(|segment| {
        !matches!(segment, "" | "." | "..")
            && !super::super::tools_workspace::workspace_access::protected_name(segment.trim_end())
    })
}

struct DiffSection<'a> {
    path: String,
    old_path: Option<String>,
    status: &'static str,
    additions: usize,
    deletions: usize,
    binary: bool,
    text: &'a str,
}

fn parse_diff_sections(raw: &str) -> (Vec<DiffSection<'_>>, bool) {
    let (body, truncated) = match raw.strip_suffix(DIFF_TRUNCATED_MARKER) {
        Some(stripped) => (stripped, true),
        None => (raw, false),
    };
    let mut starts = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        if body[pos..].starts_with("diff --git ") {
            starts.push(pos);
        }
        match body[pos..].find('\n') {
            Some(rel) => pos += rel + 1,
            None => break,
        }
    }
    let sections = starts
        .iter()
        .enumerate()
        .map(|(idx, &start)| {
            let end = starts.get(idx + 1).copied().unwrap_or(body.len());
            parse_section(&body[start..end])
        })
        .collect();
    (sections, truncated)
}

fn parse_section(text: &str) -> DiffSection<'_> {
    let (mut old_path, mut new_path, mut hdr_old, mut hdr_new) = (None, None, None, None);
    let (mut status, mut additions, mut deletions, mut binary, mut in_hunk) =
        ("modified", 0usize, 0usize, false, false);
    for line in text.lines() {
        if in_hunk {
            if !line.starts_with("@@ ") {
                if line.starts_with('+') {
                    additions += 1;
                } else if line.starts_with('-') {
                    deletions += 1;
                }
            }
            continue;
        }
        if line.starts_with("@@ ") {
            in_hunk = true;
        } else if line.starts_with("diff --git ") {
            (hdr_old, hdr_new) = parse_header_paths(line);
        } else if line.starts_with("new file mode ") {
            status = "added";
        } else if line.starts_with("deleted file mode ") {
            status = "deleted";
        } else if let Some(p) = line.strip_prefix("rename from ") {
            status = "renamed";
            old_path = Some(unquote_git_path(p));
        } else if let Some(p) = line.strip_prefix("rename to ") {
            status = "renamed";
            new_path = Some(unquote_git_path(p));
        } else if let Some(p) = line.strip_prefix("copy from ") {
            status = "copied";
            old_path = Some(unquote_git_path(p));
        } else if let Some(p) = line.strip_prefix("copy to ") {
            status = "copied";
            new_path = Some(unquote_git_path(p));
        } else if let Some(p) = line.strip_prefix("--- ")
            && p != "/dev/null"
        {
            old_path = Some(strip_ab_prefix(&unquote_git_path(p)).to_owned());
        } else if let Some(p) = line.strip_prefix("+++ ")
            && p != "/dev/null"
        {
            new_path = Some(strip_ab_prefix(&unquote_git_path(p)).to_owned());
        } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
            binary = true;
        }
    }
    let path = new_path
        .or(hdr_new)
        .or_else(|| old_path.clone())
        .or_else(|| hdr_old.clone())
        .unwrap_or_default();
    let old = old_path.or(hdr_old).filter(|o| o != &path);
    DiffSection {
        path,
        old_path: old,
        status,
        additions,
        deletions,
        binary,
        text,
    }
}

fn parse_header_paths(line: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = line.strip_prefix("diff --git ") else {
        return (None, None);
    };
    let pair = if rest.starts_with('"') {
        let bytes = rest.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i = i.saturating_add(2);
                continue;
            }
            if bytes[i] == b'"' {
                break;
            }
            i += 1;
        }
        rest.get(..=i).and_then(|lhs| {
            rest.get(i + 1..)
                .and_then(|r| r.strip_prefix(' '))
                .map(|rhs| (lhs, rhs))
        })
    } else if let Some((lhs, _)) = rest.split_once(" \"b/") {
        Some((lhs, &rest[lhs.len() + 1..]))
    } else if let Some((lhs, _)) = rest.split_once(" b/") {
        Some((lhs, &rest[lhs.len() + 1..]))
    } else {
        rest.split_once(' ')
    };
    let Some((lhs, rhs)) = pair else {
        return (None, None);
    };
    (
        Some(strip_ab_prefix(&unquote_git_path(lhs)).to_owned()),
        Some(strip_ab_prefix(&unquote_git_path(rhs)).to_owned()),
    )
}

fn unquote_git_path(raw: &str) -> String {
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return raw.to_owned();
    };
    let bytes = inner.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'0'..=b'7' => {
                    let mut val = u16::from(bytes[i] - b'0');
                    for _ in 0..2 {
                        if i + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 1]) {
                            i += 1;
                            val = (val << 3) | u16::from(bytes[i] - b'0');
                        } else {
                            break;
                        }
                    }
                    out.push((val & 0xFF) as u8);
                }
                b'a' => out.push(0x07),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0C),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'v' => out.push(0x0B),
                other => out.push(other),
            }
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_ab_prefix(path: &str) -> &str {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
}

fn normalize_diff_path(path: &str) -> String {
    let slash = path.replace('\\', "/");
    let trimmed = slash.strip_prefix("./").unwrap_or(&slash);
    trimmed.to_owned()
}

fn paginate_utf8(
    content: &str,
    offset: usize,
    max_bytes: usize,
) -> (&str, usize, Option<usize>, bool) {
    let total = content.len();
    if offset >= total {
        return ("", total, None, false);
    }
    let start = content.floor_char_boundary(offset);
    let raw_end = start.saturating_add(max_bytes).min(total);
    let mut end = content.floor_char_boundary(raw_end);
    if end == start {
        end = content
            .ceil_char_boundary(start.saturating_add(1))
            .min(total);
    }
    let has_more = end < total;
    (
        &content[start..end],
        start,
        has_more.then_some(end),
        has_more,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_paths_and_continuation_offsets_preserve_utf8() {
        let input = "diff --git a/hello.txt b/hello.txt\n--- a/hello.txt\n+++ b/hello.txt\n@@ -1 +1 @@\n-old\n+你好\n";
        let (sections, truncated) = parse_diff_sections(input);
        assert!(!truncated);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].path, "hello.txt");
        assert_eq!((sections[0].additions, sections[0].deletions), (1, 1));
        let mut result = String::new();
        let mut cursor = Some(0);
        while let Some(offset) = cursor {
            let (page, _, next, _) = paginate_utf8(input, offset, 4);
            result.push_str(page);
            assert!(next.is_none_or(|n| n > offset));
            cursor = next;
        }
        assert_eq!(result, input);
    }
}
