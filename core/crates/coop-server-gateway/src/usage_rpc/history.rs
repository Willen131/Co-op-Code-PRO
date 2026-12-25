use super::*;
#[cfg(test)]
mod tests;
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    time::Instant,
};

const CACHE: &str = "userdata/usage-model-rates.json";
const URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const LIMIT: u64 = 24 * 1024 * 1024;

fn cache(home: &Path) -> Value {
    fs::File::open(home.join(CACHE))
        .ok()
        .and_then(|f| serde_json::from_reader(f.take(LIMIT)).ok())
        .unwrap_or(Value::Null)
}
fn rates(v: &Value) -> Option<[f64; 4]> {
    let input = v["input_cost_per_token"].as_f64()?;
    let output = v["output_cost_per_token"].as_f64()?;
    let values = [
        input,
        v["cache_read_input_token_cost"].as_f64().unwrap_or(input),
        v["cache_creation_input_token_cost"]
            .as_f64()
            .unwrap_or(input),
        output,
    ];
    values
        .iter()
        .all(|n| n.is_finite() && *n >= 0.)
        .then_some(values)
}
fn status(data: &Value, fresh: bool) -> Value {
    let known = data["document"]
        .as_object()
        .map(|m| m.values().filter(|v| rates(v).is_some()).count())
        .unwrap_or(0);
    json!({"source":"LiteLLM","status":if known==0{"unavailable"}else if fresh{"fresh"}else{"cached"},
        "fetchedAt":data["fetchedAtMs"].as_i64().map(|t|format_unix_secs_rfc3339(t/1000)),"knownModels":known})
}
async fn download() -> Option<Value> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .ok()?;
    let mut response = client.get(URL).send().await.ok()?.error_for_status().ok()?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if data.len() + chunk.len() > LIMIT as usize {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    let doc: Value = serde_json::from_slice(&data).ok()?;
    if !doc.as_object()?.values().any(|v| rates(v).is_some()) {
        return None;
    }
    Some(json!({"fetchedAtMs":unix_now_secs()*1000,"document":doc}))
}
pub(super) async fn refresh(home: &Path) -> Result<Value> {
    let latest = download().await;
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        if let Some(doc) = latest {
            crate::settings_secrets::persist_json_atomic_safe(&home.join(CACHE), &doc)?;
            Ok(status(&doc, true))
        } else {
            Ok(status(&cache(&home), false))
        }
    })
    .await
    .map_err(|_| failed())?
}

pub(super) fn summary(home: &Path, input: &Value, settings: &Value) -> Result<Value> {
    let profile = std::env::home_dir().ok_or_else(failed)?;
    let codex = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| profile.join(".codex"));
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| profile.join(".claude"));
    aggregate(
        home,
        input,
        settings,
        &[
            ("codex", codex.join("sessions")),
            ("codex", codex.join("archived_sessions")),
            ("claude", claude.join("projects")),
        ],
    )
}

#[derive(Default)]
struct Bucket {
    tokens: [u64; 5],
    records: u64,
    sessions: BTreeSet<String>,
}
fn matches(filter: &Value, provider: &str, model: &str) -> bool {
    let applies =
        |r: &Value| r["model"] == model && r.get("provider").is_none_or(|p| p == provider);
    filter["include"]
        .as_array()
        .is_none_or(|a| a.iter().any(applies))
        && !filter["exclude"]
            .as_array()
            .is_some_and(|a| a.iter().any(applies))
}
fn files(root: &Path, depth: usize, out: &mut Vec<PathBuf>, skipped: &mut usize) {
    if depth > 12 || out.len() >= 10000 {
        *skipped += 1;
        return;
    }
    let Ok(items) = fs::read_dir(root) else {
        *skipped += 1;
        return;
    };
    for item in items.flatten() {
        if out.len() >= 10000 {
            *skipped += 1;
            break;
        }
        let Ok(kind) = item.file_type() else { continue };
        let path = item.path();
        if kind.is_dir() {
            files(&path, depth + 1, out, skipped);
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
            out.push(path);
        }
    }
}
fn tokens(provider: &str, v: &Value) -> Option<[u64; 5]> {
    let usage = if provider == "codex" && v["payload"]["type"] == "token_count" {
        &v["payload"]["info"]["last_token_usage"]
    } else if provider == "claude" && v["type"] == "assistant" {
        &v["message"]["usage"]
    } else {
        return None;
    };
    let input = usage["input_tokens"].as_u64()?;
    let cached = usage["cached_input_tokens"]
        .as_u64()
        .or(usage["cache_read_input_tokens"].as_u64())
        .unwrap_or_default();
    Some([
        if provider == "codex" {
            input.saturating_sub(cached)
        } else {
            input
        },
        cached,
        usage["cache_creation_input_tokens"]
            .as_u64()
            .unwrap_or_default(),
        usage["output_tokens"].as_u64()?,
        usage["reasoning_output_tokens"]
            .as_u64()
            .unwrap_or_default(),
    ])
}
fn aggregate(
    home: &Path,
    input: &Value,
    settings: &Value,
    roots: &[(&str, PathBuf)],
) -> Result<Value> {
    let started = Instant::now();
    let db = rusqlite::Connection::open_in_memory().map_err(|_| failed())?;
    let bad = || invalid("Invalid usage date range or unsupported time zone.");
    let since = input["sinceDay"].as_str().ok_or_else(bad)?;
    let until = input["untilDay"].as_str().ok_or_else(bad)?;
    if since > until
        || !db
            .query_row(
                "SELECT coalesce(date(?1,'+0 days')=?1 AND date(?2,'+0 days')=?2,0)",
                [since, until],
                |r| r.get::<_, bool>(0),
            )
            .map_err(|_| failed())?
    {
        return Err(bad());
    }
    let offset = match input["timeZone"].as_str() {
        Some("UTC" | "Etc/UTC" | "GMT" | "Etc/GMT") => "+0 hours",
        Some("Asia/Singapore" | "Asia/Shanghai" | "Asia/Taipei" | "Asia/Hong_Kong") => "+8 hours",
        Some("Asia/Tokyo" | "Asia/Seoul") => "+9 hours",
        Some("Asia/Kolkata") => "+330 minutes",
        _ => return Err(bad()),
    };
    let hourly = match input["resolution"].as_str() {
        None | Some("day") => false,
        Some("hour") => true,
        _ => return Err(bad()),
    };
    let mut stamp=db.prepare("SELECT date(?1,?2),strftime('%Y-%m-%dT%H:00:00.000Z',?1)
        WHERE (?3 IS NULL OR julianday(?1)>=julianday(?3)) AND (?4 IS NULL OR julianday(?1)<julianday(?4))").map_err(|_|failed())?;
    let prices = cache(home);
    let mut sources = Vec::new();
    let mut groups: BTreeMap<(String, String, String, String, String), Bucket> = BTreeMap::new();
    let host = std::env::var("COOP_CODE_HOST_ID")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "localhost".into());
    let mut seen = BTreeSet::new();
    let mut remaining = 512 * 1024 * 1024u64;
    for (provider, dir) in roots {
        let path = dir.to_string_lossy().into_owned();
        let mut distinct = BTreeSet::new();
        let (mut scanned, mut skipped, mut malformed) = (0usize, 0usize, 0usize);
        let mut entries = Vec::new();
        if dir.is_dir() {
            files(dir, 0, &mut entries, &mut skipped);
        }
        entries.sort();
        for file in entries.into_iter().rev() {
            let Ok(source) = fs::File::open(&file) else {
                skipped += 1;
                continue;
            };
            let size = source.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
            if size > remaining {
                skipped += 1;
                continue;
            }
            remaining -= size;
            scanned += 1;
            let mut model = String::new();
            let mut session = file.to_string_lossy().into_owned();
            let mut reader = BufReader::new(source.take(size));
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader
                    .by_ref()
                    .take(4 * 1024 * 1024)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) => break,
                    Err(_) => {
                        skipped += 1;
                        break;
                    }
                    _ => {}
                }
                if line.len() == 4 * 1024 * 1024 && !line.ends_with(b"\n") {
                    let _ = reader.skip_until(b'\n');
                    malformed += 1;
                    continue;
                }
                let Ok(row) = serde_json::from_slice::<Value>(&line) else {
                    malformed += 1;
                    continue;
                };
                if row["type"] == "session_meta"
                    && let Some(id) = row["payload"]["id"].as_str()
                {
                    session = id.to_owned();
                }
                if let Some(id) = row["sessionId"].as_str() {
                    session = id.to_owned();
                }
                if let Some(m) = row["message"]["model"]
                    .as_str()
                    .or(row["payload"]["model"].as_str())
                {
                    model = m.to_owned();
                }
                let Some(counts) = tokens(provider, &row) else {
                    continue;
                };
                if model.is_empty() || !matches(&input["modelFilter"], provider, &model) {
                    continue;
                }
                let Ok((day, hour)) = stamp.query_row(
                    rusqlite::params![
                        row["timestamp"].as_str(),
                        offset,
                        input["sinceTime"].as_str(),
                        input["untilTime"].as_str()
                    ],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                ) else {
                    continue;
                };
                if day.as_str() < since || day.as_str() > until {
                    continue;
                }
                let event = row["message"]["id"]
                    .as_str()
                    .or(row["timestamp"].as_str())
                    .unwrap_or_default();
                if !seen.insert((provider, session.clone(), event.to_owned(), counts)) {
                    continue;
                }
                distinct.insert(session.clone());
                let group = groups
                    .entry((
                        day,
                        if hourly { hour } else { String::new() },
                        provider.to_string(),
                        path.clone(),
                        model.clone(),
                    ))
                    .or_default();
                group.records += 1;
                group.sessions.insert(session.clone());
                for (slot, value) in group.tokens.iter_mut().zip(counts) {
                    *slot = slot.saturating_add(value);
                }
            }
        }
        sources.push(json!({"fingerprint":{"hostId":host,"provider":provider,"resolvedHomePath":path,"volumeId":""},
            "status":if !dir.is_dir(){"missing"}else if skipped+malformed>0{"partial"}else{"ok"},
            "scannedFiles":scanned,"skippedFiles":skipped,"malformedRecords":malformed,"distinctSessions":distinct.len(),"message":null}));
    }
    let mut buckets = Vec::new();
    for ((day, hour, provider, path, model), group) in groups {
        let [input_count, cached, created, output, reasoning] = group.tokens;
        let overrides = &settings["usagePriceOverrides"][&model];
        let prices = if let (Some(i), Some(o)) = (
            overrides["inputCostPerMillionTokens"].as_f64(),
            overrides["outputCostPerMillionTokens"].as_f64(),
        ) {
            Some(
                [
                    i,
                    overrides["cacheReadCostPerMillionTokens"]
                        .as_f64()
                        .unwrap_or(i),
                    overrides["cacheWriteCostPerMillionTokens"]
                        .as_f64()
                        .unwrap_or(i),
                    o,
                ]
                .map(|v| v / 1_000_000.),
            )
        } else {
            rates(&prices["document"][&model])
        };
        let [i, r, w, o] = prices.unwrap_or_default();
        let (inc, read, write, out) = (
            i * input_count as f64,
            r * cached as f64,
            w * created as f64,
            o * output as f64,
        );
        let mut bucket = json!({"day":day,"provider":provider,"model":model,"sourcePath":path,
            "totals":{"uncachedInputTokens":input_count,"cachedInputTokens":cached,"cacheCreationTokens":created,"outputTokens":output,"reasoningTokens":reasoning},
            "costUsd":inc+read+write+out,"cacheSavingsUsd":(i-r)*cached as f64,"categoryCostUsd":{"input":inc,"cacheRead":read,"cacheWrite":write,"output":out},
            "costSource":if prices.is_some(){"modelPriced"}else{"unpriced"},"records":group.records,"sessions":group.sessions.len(),
            "unpricedRecords":if prices.is_some(){0}else{group.records},"unpricedTokens":if prices.is_some(){0}else{group.tokens[..4].iter().fold(0u64,|a,b|a.saturating_add(*b))}});
        if hourly {
            bucket["hourStart"] = json!(hour);
        }
        buckets.push(bucket);
    }
    let mut result = json!({"contractVersion":6,"readAt":format_unix_secs_rfc3339(unix_now_secs()),"timeZone":input["timeZone"],
        "sinceDay":since,"untilDay":until,"buckets":buckets,"sources":sources,"pricing":status(&prices,false),"scanDurationMs":started.elapsed().as_millis() as u64});
    if let Some(filter) = input.get("modelFilter") {
        result["modelFilter"] = filter.clone();
    }
    Ok(result)
}
