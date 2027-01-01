//! Batch read-only workspace inspection (1-8 list/search/read requests) with fair trimming across both response representations.
//! Reuses validated workspace root and workspace_read::inspect

use super::*;

const MAX_BATCH_REQUESTS: usize = 8;
const MAX_BATCH_BYTES: usize = super::super::response::SAFE_JSON_BYTES;

pub(super) fn read_batch(shell: &ShellStore, canon_root: &Path, args: &Value) -> ResultValue {
    for key in ["path", "query", "regex", "startLine", "endLine", "limit"] {
        if args.get(key).is_some_and(|v| !v.is_null()) {
            return Err(error(format!(
                "`{key}` must be placed inside `requests` in `batch` mode."
            )));
        }
    }
    let requests = args
        .get("requests")
        .and_then(Value::as_array)
        .filter(|arr| (1..=MAX_BATCH_REQUESTS).contains(&arr.len()))
        .ok_or_else(|| error("`requests` must contain 1 to 8 items."))?;

    let mut modes = Vec::with_capacity(requests.len());
    for (idx, req) in requests.iter().enumerate() {
        let obj = req
            .as_object()
            .ok_or_else(|| error(format!("Request {idx} must be an object.")))?;
        for key in obj.keys() {
            if !matches!(
                key.as_str(),
                "mode" | "path" | "query" | "regex" | "startLine" | "endLine" | "limit"
            ) {
                return Err(error(format!(
                    "Request {idx} contains unsupported field `{key}`."
                )));
            }
        }
        let req_mode = opt_str(req, "mode", 16)?
            .filter(|m| matches!(*m, "list" | "search" | "read"))
            .ok_or_else(|| error(format!("Request {idx} has invalid or missing `mode`.")))?;
        modes.push(req_mode);
    }

    let root_str = strip_verbatim(canon_root).display().to_string();
    let mut results = Vec::with_capacity(requests.len());
    for (idx, (req, req_mode)) in requests.iter().zip(modes).enumerate() {
        match workspace_read::inspect(shell, canon_root, req_mode, req) {
            Ok(mut item) => {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("workspaceRoot");
                    obj.insert(String::from("index"), json!(idx));
                    obj.insert(String::from("ok"), json!(true));
                }
                results.push(item);
            }
            Err(err) => {
                let mut entry = json!({
                    "index": idx,
                    "mode": req_mode,
                    "ok": false,
                    "error": err.to_string().chars().take(512).collect::<String>(),
                });
                if let Some(p) = req.get("path").and_then(Value::as_str) {
                    entry["path"] = json!(p);
                }
                results.push(entry);
            }
        }
    }

    let payload = json!({
        "mode": "batch",
        "workspaceRoot": root_str,
        "results": results,
        "truncated": false,
    });
    fit_batch_budget(payload)
}

fn json_len(value: &Value) -> Result<usize, McpError> {
    Ok(serde_json::to_vec(value)?.len())
}

fn fair_cap(avail: usize, sizes: &[usize]) -> usize {
    if sizes.is_empty() {
        return avail;
    }
    let mut sorted = sizes.to_vec();
    sorted.sort_unstable();
    let (mut rem, mut left) = (avail, sorted.len());
    for size in sorted {
        let share = rem / left;
        if size <= share {
            rem = rem.saturating_sub(size);
            left -= 1;
        } else {
            return share;
        }
    }
    avail
}

fn trim_read_content(text: &str, max_json_bytes: usize) -> Result<(String, usize), McpError> {
    if text.is_empty() || max_json_bytes <= 2 {
        return Ok((String::new(), 0));
    }
    let lines: Vec<&str> = text.lines().collect();
    let (mut lo, mut hi) = (0usize, lines.len());
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        let candidate = lines[..mid].join("\n");
        if serde_json::to_vec(&candidate)?.len() <= max_json_bytes {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo > 0 {
        return Ok((lines[..lo].join("\n"), lo));
    }
    let Some(&first) = lines.first() else {
        return Ok((String::new(), 0));
    };
    let (mut b_lo, mut b_hi) = (0usize, first.len());
    while b_lo < b_hi {
        let mid = b_lo + (b_hi - b_lo).div_ceil(2);
        let cut = first.floor_char_boundary(mid);
        if cut == b_lo {
            break;
        }
        if serde_json::to_vec(&first[..cut])?.len() <= max_json_bytes {
            b_lo = cut;
        } else {
            b_hi = cut.saturating_sub(1);
        }
    }
    let cut = first.floor_char_boundary(b_lo);
    Ok((first[..cut].to_owned(), usize::from(cut > 0)))
}

fn trim_array_field(item: &mut Value, field: &str, cap: usize) -> Result<bool, McpError> {
    let Some(orig) = item
        .get_mut(field)
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
    else {
        return Ok(false);
    };
    let orig_len = orig.len();
    let base = json_len(item)?.saturating_add(12);
    let mut budget = cap.saturating_sub(base);
    let mut kept = Vec::with_capacity(orig_len);
    for entry in orig {
        let cost = json_len(&entry)?.saturating_add(usize::from(!kept.is_empty()));
        if cost > budget {
            break;
        }
        budget -= cost;
        kept.push(entry);
    }
    let changed = kept.len() < orig_len;
    item[field] = Value::Array(kept);
    if changed {
        item["truncated"] = json!(true);
    }
    Ok(changed)
}

fn trim_item_to_cap(item: &mut Value, cap: usize) -> Result<bool, McpError> {
    if json_len(item)? <= cap {
        return Ok(false);
    }
    match item["mode"].as_str() {
        Some("read") if item["ok"] == true => {
            let Some(text) = item["content"].as_str().map(str::to_owned) else {
                return Ok(false);
            };
            if text.is_empty() {
                return Ok(false);
            }
            item["content"] = json!("");
            let base = json_len(item)?.saturating_add(16);
            let max_json = cap.saturating_sub(base).saturating_add(2);
            let (trimmed, kept_lines) = trim_read_content(&text, max_json)?;
            let changed = trimmed.len() < text.len();
            item["content"] = json!(trimmed);
            if changed {
                if let Some(start) = item["startLine"].as_u64() {
                    let end = if kept_lines > 0 {
                        start.saturating_add(kept_lines as u64).saturating_sub(1)
                    } else {
                        start.saturating_sub(1)
                    };
                    item["endLine"] = json!(end);
                }
                item["truncated"] = json!(true);
            }
            Ok(changed)
        }
        Some("list") if item["ok"] == true => trim_array_field(item, "entries", cap),
        Some("search") if item["ok"] == true => trim_array_field(item, "matches", cap),
        _ => Ok(false),
    }
}

fn is_trimmable(item: &Value) -> bool {
    if item["ok"] != true {
        return false;
    }
    match item["mode"].as_str() {
        Some("read") => item["content"].as_str().is_some_and(|s| !s.is_empty()),
        Some("list") => item["entries"].as_array().is_some_and(|a| !a.is_empty()),
        Some("search") => item["matches"].as_array().is_some_and(|a| !a.is_empty()),
        _ => false,
    }
}

fn shrink_item_step(item: &mut Value) -> bool {
    match item["mode"].as_str() {
        Some("list") => {
            if item["entries"].as_array_mut().and_then(Vec::pop).is_some() {
                item["truncated"] = json!(true);
                return true;
            }
        }
        Some("search") => {
            if item["matches"].as_array_mut().and_then(Vec::pop).is_some() {
                item["truncated"] = json!(true);
                return true;
            }
        }
        Some("read") => {
            if let Some(text) = item["content"].as_str()
                && !text.is_empty()
            {
                let cut = text.floor_char_boundary(text.len() / 2);
                let next = text[..cut].to_owned();
                let kept_lines = next.lines().count();
                item["content"] = json!(next);
                if let Some(start) = item["startLine"].as_u64() {
                    let end = if kept_lines > 0 {
                        start.saturating_add(kept_lines as u64).saturating_sub(1)
                    } else {
                        start.saturating_sub(1)
                    };
                    item["endLine"] = json!(end);
                }
                item["truncated"] = json!(true);
                return true;
            }
        }
        _ => {}
    }
    false
}

fn fit_batch_budget(mut payload: Value) -> ResultValue {
    let total = json_len(&payload)?;
    if total <= MAX_BATCH_BYTES {
        return Ok(payload);
    }
    let mut any_trimmed = false;
    if let Some(results) = payload["results"].as_array_mut() {
        let sizes: Vec<usize> = results
            .iter()
            .map(json_len)
            .collect::<Result<Vec<_>, _>>()?;
        let items_sum: usize = sizes.iter().sum();
        let overhead = total.saturating_sub(items_sum).saturating_add(32);
        let avail = MAX_BATCH_BYTES.saturating_sub(overhead);
        let cap = fair_cap(avail, &sizes);
        for item in results.iter_mut() {
            if trim_item_to_cap(item, cap)? {
                any_trimmed = true;
            }
        }
    }
    if any_trimmed {
        payload["truncated"] = json!(true);
    }
    while json_len(&payload)? > MAX_BATCH_BYTES {
        let mut changed = false;
        if let Some(results) = payload["results"].as_array_mut() {
            let mut best: Option<(usize, usize)> = None;
            for (idx, item) in results.iter().enumerate() {
                if is_trimmable(item) {
                    let sz = json_len(item)?;
                    if best.is_none_or(|(_, bsz)| sz > bsz) {
                        best = Some((idx, sz));
                    }
                }
            }
            if let Some((idx, sz)) = best {
                let target = sz.saturating_sub((sz / 4).max(64));
                changed = trim_item_to_cap(&mut results[idx], target)?
                    || shrink_item_step(&mut results[idx]);
            }
        }
        if !changed {
            break;
        }
        payload["truncated"] = json!(true);
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fair_batch_trimming_preserves_small_items_and_bounds_total_bytes() -> Result<(), McpError> {
        let big_line = format!("1: {}", "汉".repeat(6000));
        let payload = json!({
            "mode": "batch",
            "workspaceRoot": "/repo",
            "truncated": false,
            "results": [
                {"index":0,"ok":true,"mode":"read","path":"a.txt","startLine":1,"endLine":1,"totalLines":1,"truncated":false,"content":big_line},
                {"index":1,"ok":true,"mode":"read","path":"b.txt","startLine":1,"endLine":1,"totalLines":1,"truncated":false,"content":big_line},
                {"index":2,"ok":true,"mode":"read","path":"c.txt","startLine":1,"endLine":1,"totalLines":1,"truncated":false,"content":"1: tiny"}
            ]
        });
        let trimmed = fit_batch_budget(payload)?;
        assert!(json_len(&trimmed)? <= MAX_BATCH_BYTES);
        assert_eq!(trimmed["truncated"], true);
        assert_eq!(trimmed["results"][2]["truncated"], false);
        assert_eq!(trimmed["results"][2]["content"], "1: tiny");
        let a_len = trimmed["results"][0]["content"]
            .as_str()
            .map_or(0, str::len);
        let b_len = trimmed["results"][1]["content"]
            .as_str()
            .map_or(0, str::len);
        assert!(a_len > 2000 && b_len > 2000);
        assert!(a_len.abs_diff(b_len) < 1024);
        Ok(())
    }
}
