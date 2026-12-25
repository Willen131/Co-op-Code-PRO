//! @layer L3
//! @purpose Find visible thread entries on one SQLite reader snapshot.
//! @invariants Validate all fallible work before exposing a value-only stream.
//! @public-surface dispatch

mod render;
mod snapshot;
#[cfg(test)]
mod tests;

use crate::{GatewayError, ws_rpc::WsRpcOutcome};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Result<T> = std::result::Result<T, GatewayError>;

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid thread search request".into(),
    }
}

fn unavailable(reason: &str) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}

fn id(v: &Value) -> Result<&str> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)
}

fn integer(v: &Value) -> Result<i64> {
    v.as_i64()
        .filter(|n| n.unsigned_abs() <= 9_007_199_254_740_991)
        .ok_or_else(invalid)
}

fn index(v: &Value) -> Result<usize> {
    integer(v)?.try_into().map_err(|_| invalid())
}

struct Input {
    thread: String,
    query: String,
    skills: HashMap<String, String>,
    index: Option<usize>,
    offset: i64,
    start: Option<(String, usize)>,
}

impl Input {
    fn parse(v: &Value) -> Result<Self> {
        let query = id(&v["query"])?;
        if query.encode_utf16().count() > 200
            || v.get("theme").is_some_and(|t| t != "dark" && t != "light")
        {
            return Err(invalid());
        }
        let mut skills = HashMap::new();
        if let Some(values) = v.get("skills") {
            let short = |v: &Value| {
                v.as_str()
                    .filter(|s| s.encode_utf16().count() <= 200)
                    .map(str::to_owned)
                    .ok_or_else(invalid)
            };
            for item in values
                .as_array()
                .filter(|a| a.len() <= 1000)
                .ok_or_else(invalid)?
            {
                let name = short(&item["name"])?;
                let label = item.get("displayName").map(short).transpose()?;
                let display = label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&name)
                    .to_owned();
                skills.entry(name).or_insert(display);
            }
        }
        Ok(Self {
            thread: id(&v["threadId"])?.to_owned(),
            query: fold(query),
            skills,
            index: v.get("index").map(index).transpose()?,
            offset: v
                .get("offset")
                .map(integer)
                .transpose()?
                .unwrap_or_default(),
            start: match v.get("start") {
                Some(s) => Some((id(&s["entryId"])?.to_owned(), index(&s["occurrence"])?)),
                None => None,
            },
        })
    }
}

fn fold(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            'ς' => 'σ',
            '‘' | '’' => '\'',
            'İ' => 'i',
            _ => ch.to_lowercase().next().unwrap_or(ch),
        })
        .collect()
}

struct Entry {
    id: String,
    run: Option<String>,
    segments: Vec<String>,
    count: Option<usize>,
}

impl Entry {
    fn count(&mut self, query: &str) -> usize {
        *self.count.get_or_insert_with(|| {
            self.segments
                .iter()
                .map(|s| fold(s).matches(query).count())
                .sum()
        })
    }

    fn selected(&self, occurrence: usize) -> Value {
        json!({"entryId": self.id, "runId": self.run, "occurrence": occurrence})
    }
}

struct Scan {
    sequence: u64,
    entries: Vec<Entry>,
    input: Input,
}

impl Scan {
    fn preview(&mut self, tx: &mpsc::Sender<Value>) -> Option<Value> {
        if self.input.index.is_some() || self.input.offset != 0 || self.entries.is_empty() {
            return None;
        }
        let (anchor, skip) = self
            .input
            .start
            .as_ref()
            .and_then(|(id, n)| {
                self.entries
                    .iter()
                    .position(|e| &e.id == id)
                    .map(|i| (i, *n))
            })
            .unwrap_or_default();
        let len = self.entries.len();
        for step in 0..=len {
            if tx.is_closed() {
                return None;
            }
            let entry = &mut self.entries[(anchor + step) % len];
            let occurrence = if step == 0 { skip } else { 0 };
            if occurrence < entry.count(&self.input.query) {
                return Some(json!({"complete":false,"snapshotSequence":self.sequence,
                    "totalMatches":1,"activeIndex":0,"match":entry.selected(occurrence)}));
            }
        }
        None
    }

    fn finish(mut self, cancelled: impl Fn() -> bool) -> Option<Value> {
        let mut matches = Vec::new();
        let mut total = 0usize;
        let mut anchor = None;
        for (i, entry) in self.entries.iter_mut().enumerate() {
            if cancelled() {
                return None;
            }
            let count = entry.count(&self.input.query);
            if anchor.is_none()
                && let Some((id, n)) = &self.input.start
                && *id == entry.id
            {
                anchor = Some(total + count.min(*n));
            }
            if count > 0 {
                matches.push((i, total, count));
            }
            total += count;
        }
        let active = match self.input.index {
            Some(index) => index.min(total.saturating_sub(1)),
            None if total > 0 => (anchor.unwrap_or_default() as i64 + self.input.offset)
                .rem_euclid(total as i64) as usize,
            None => 0,
        };
        let pos = matches
            .partition_point(|(_, start, _)| *start <= active)
            .saturating_sub(1);
        let selected = matches
            .get(pos)
            .map(|&(i, start, _)| self.entries[i].selected(active - start));
        let n = matches.len();
        let navigation: Vec<_> = (0..n.min(17))
            .map(|j| {
                let (i, start, count) = matches[if n <= 17 { j } else { (pos + n + j - 8) % n }];
                let entry = &self.entries[i];
                json!({"entryId":entry.id,"runId":entry.run,"startIndex":start,"count":count})
            })
            .collect();
        Some(
            json!({"snapshotSequence":self.sequence,"totalMatches":total,"activeIndex":active,
            "match":selected,"navigation":navigation}),
        )
    }
}

async fn stream(mut scan: Scan, tx: mpsc::Sender<Value>) {
    let sender = tx.clone();
    let Ok((scan, preview)) = tokio::task::spawn_blocking(move || {
        let preview = scan.preview(&sender);
        (scan, preview)
    })
    .await
    else {
        return;
    };
    if let Some(first) = preview
        && tx.send(first).await.is_err()
    {
        return;
    }
    // Do not start the remaining scan until the receiver has taken the preview.
    let Ok(permit) = tx.clone().reserve_owned().await else {
        return;
    };
    let _ = tokio::task::spawn_blocking(move || {
        if let Some(result) = scan.finish(|| tx.is_closed()) {
            permit.send(result);
        }
    })
    .await;
}

pub async fn dispatch(
    method: &str,
    payload: Value,
    sqlite: Arc<SqliteKernel>,
) -> Result<WsRpcOutcome> {
    let live = match method {
        "orchestration.searchThread" => false,
        "orchestration.searchThreadStream" => true,
        _ => {
            return Err(GatewayError::UnknownMethod {
                method: method.to_owned(),
            });
        }
    };
    let input = Input::parse(&payload)?;
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        let scan = snapshot::load(&sqlite, input, &cancel)?;
        if live {
            let (tx, rx) = mpsc::channel(1);
            tokio::spawn(stream(scan, tx));
            Ok(WsRpcOutcome::LiveStream {
                initial_chunks: vec![],
                rx,
                is_terminal: false,
            })
        } else {
            scan.finish(|| cancel.is_cancelled())
                .map(WsRpcOutcome::Unary)
                .ok_or_else(|| unavailable("Thread search cancelled"))
        }
    })
    .await
    .map_err(|_| unavailable("Thread search worker failed"))?
}
