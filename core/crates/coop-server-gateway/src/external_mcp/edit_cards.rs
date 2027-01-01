use coop_primitives::truncate_for_transport;
use serde_json::{Value, json};
const MAX_DIFF_BYTES: usize = 8 * 1024;
fn diff_path(prefix: char, rel: &str) -> String {
    let raw = format!("{prefix}/{rel}");
    if rel
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\\'))
    {
        serde_json::to_string(&raw).unwrap_or(raw)
    } else {
        raw
    }
}

fn push_lines<'a>(buf: &mut String, sigil: char, lines: impl Iterator<Item = &'a str>) {
    for line in lines {
        if buf.len() > MAX_DIFF_BYTES + 256 {
            break;
        }
        buf.push(sigil);
        let end = (MAX_DIFF_BYTES + 257 - buf.len()).min(line.len());
        buf.push_str(&line[..line.floor_char_boundary(end)]);
        buf.push('\n');
    }
}

fn build_unified_diff(
    rel: &str,
    old: Option<&str>,
    new: Option<&str>,
) -> (usize, usize, Option<String>) {
    let (a, b) = (diff_path('a', rel), diff_path('b', rel));
    match (old, new) {
        (None, Some(text)) | (Some(text), None) => {
            let added = old.is_none();
            let n = text.lines().count();
            if n == 0 {
                return (0, 0, None);
            }

            let (from, to, hunk, sigil) = if added {
                ("/dev/null", b.as_str(), format!("@@ -0,0 +1,{n} @@"), '+')
            } else {
                (a.as_str(), "/dev/null", format!("@@ -1,{n} +0,0 @@"), '-')
            };
            let mut buf = format!("diff --git {a} {b}\n--- {from}\n+++ {to}\n{hunk}\n");
            push_lines(&mut buf, sigil, text.lines());
            let diff = Some(truncate_for_transport(&buf, MAX_DIFF_BYTES).0);
            if added { (n, 0, diff) } else { (0, n, diff) }
        }
        (Some(before), Some(after)) => {
            let (old_len, new_len) = (before.lines().count(), after.lines().count());
            let prefix = before
                .lines()
                .zip(after.lines())
                .take_while(|(a, b)| a == b)
                .count();
            let suffix = before
                .lines()
                .rev()
                .zip(after.lines().rev())
                .take(old_len.min(new_len) - prefix)
                .take_while(|(a, b)| a == b)
                .count();
            let (old_end, new_end) = (old_len - suffix, new_len - suffix);
            let (deletions, additions) = (old_end - prefix, new_end - prefix);
            if additions == 0 && deletions == 0 {
                return (0, 0, None);
            }
            let (cs, co, cn) = (
                prefix.saturating_sub(3),
                (old_end + 3).min(old_len),
                (new_end + 3).min(new_len),
            );
            let (oc, nc) = (co - cs, cn - cs);
            let (os, ns) = (
                if oc == 0 { cs } else { cs + 1 },
                if nc == 0 { cs } else { cs + 1 },
            );
            let mut buf =
                format!("diff --git {a} {b}\n--- {a}\n+++ {b}\n@@ -{os},{oc} +{ns},{nc} @@\n");
            push_lines(&mut buf, ' ', before.lines().skip(cs).take(prefix - cs));
            push_lines(&mut buf, '-', before.lines().skip(prefix).take(deletions));
            push_lines(&mut buf, '+', after.lines().skip(prefix).take(additions));
            push_lines(
                &mut buf,
                ' ',
                before.lines().skip(old_end).take(co - old_end),
            );
            (
                additions,
                deletions,
                Some(truncate_for_transport(&buf, MAX_DIFF_BYTES).0),
            )
        }
        (None, None) => (0, 0, None),
    }
}

pub(super) fn build_text_card(
    op: &str,
    action: &str,
    rel: &str,
    old: Option<&[u8]>,
    new: Option<&str>,
    reps: Option<usize>,
) -> (Value, Value) {
    let (additions, deletions, diff_str) = match old {
        Some(bytes) => std::str::from_utf8(bytes)
            .map_or((0, 0, None), |s| build_unified_diff(rel, Some(s), new)),
        None => build_unified_diff(rel, None, new),
    };
    let verb = match op {
        "write" => "Write",
        "patch" => "Patch",
        _ => "Delete",
    };
    let mut card = json!({
        "type": "file_change", "title": format!("{verb} {rel}"), "fileName": rel,
        "additions": additions, "deletions": deletions, "changes": [{"operation": action, "path": rel}]
    });
    if let Some(diff) = diff_str {
        card["diffStr"] = json!(diff);
    }
    let mut summary = json!({"op": op, "action": action, "path": rel, "additions": additions, "deletions": deletions});
    if let Some(text) = new {
        summary["bytes"] = json!(text.len());
    }
    if let Some(count) = reps {
        summary["replacements"] = json!(count);
    }
    (card, summary)
}

pub(super) fn build_move_card(old_rel: &str, new_rel: &str) -> (Value, Value) {
    let (a, b) = (diff_path('a', old_rel), diff_path('b', new_rel));
    let diff = format!("diff --git {a} {b}\nrename from {old_rel}\nrename to {new_rel}\n");
    let card = json!({
        "type": "file_change", "title": format!("Move {old_rel} -> {new_rel}"), "fileName": new_rel,
        "additions": 0, "deletions": 0, "diffStr": truncate_for_transport(&diff, MAX_DIFF_BYTES).0,
        "changes": [{"operation": "move", "path": new_rel, "oldPath": old_rel}]
    });
    let summary = json!({"op": "move", "action": "move", "path": new_rel, "oldPath": old_rel, "additions": 0, "deletions": 0});
    (card, summary)
}
