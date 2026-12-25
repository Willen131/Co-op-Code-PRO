//! @layer L2
//! @purpose Composer `@` 11+1 context projection, citation expansion, sender notes and attachment blocks
//! @invariants Pure in-memory transforms; zero disk I/O; zero panics; escapes XML envelope tags
//! @public-surface project_composer_context_for_provider, expand_assistant_citations_for_provider, with_message_sender_note, format_message_with_attachment_paths, escape_composer_context_payload_text, COMPOSER_CONTEXT_MAX_RECORDS, PROVIDER_SEND_TURN_MAX_INPUT_CHARS

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

pub use crate::composer_context_attachments::format_message_with_attachment_paths;
pub use crate::composer_context_citations::{
    PROVIDER_SEND_TURN_MAX_INPUT_CHARS, expand_assistant_citations_for_provider,
};
use crate::composer_context_citations::expand_assistant_citations_raw;
pub use crate::composer_context_format::{
    KNOWN_COMPOSER_CONTEXT_KINDS, escape_composer_context_payload_text,
};
use crate::composer_context_format::{
    format_envelope_entry, format_record_payload, json_string, truncate_chars,
    wrap_context_envelope,
};

pub const COMPOSER_CONTEXT_MAX_RECORDS: usize = 200;
const COMPOSER_CONTEXT_HREF_PREFIX: &str = "coop-context://v1/";
const COMPOSER_CONTEXT_LABEL_MAX_CHARS: usize = 200;
const COMPOSER_CONTEXT_MAX_SERIALIZED_CHARS: usize = 16_000_000;

#[derive(Debug, Clone)]
struct ContextOccurrence {
    kind: String,
    context_id: String,
    label: String,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone)]
struct IndexedRecord {
    kind: String,
    body: String,
}

fn context_link_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(!?)\[([^\[\]\n]{0,512})\]\((coop-context://v1/[^\s)]{1,200})\)").ok()
    })
    .as_ref()
}

fn leading_command_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*(?:/|\p{Sc}[a-zA-Z0-9:_-]*[a-zA-Z])").ok())
        .as_ref()
}

fn is_valid_context_kind(kind: &str) -> bool {
    let bytes = kind.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn is_valid_context_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

fn parse_composer_context_href(href: &str) -> Option<(&str, &str)> {
    let rest = href.strip_prefix(COMPOSER_CONTEXT_HREF_PREFIX)?;
    let (kind, context_id) = rest.split_once('/')?;
    if context_id.contains('/') || !is_valid_context_kind(kind) || !is_valid_context_id(context_id)
    {
        return None;
    }
    Some((kind, context_id))
}

fn sanitize_composer_context_label(label: &str, kind: &str) -> String {
    let replaced: String = label
        .chars()
        .map(|ch| match ch {
            '[' | ']' | '\\' | '\r' | '\n' => ' ',
            _ => ch,
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = truncate_chars(&collapsed, COMPOSER_CONTEXT_LABEL_MAX_CHARS);
    if cleaned.is_empty() {
        kind.to_owned()
    } else {
        cleaned.to_owned()
    }
}

fn kind_display_name(kind: &str) -> String {
    let spaced = kind.replace('-', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn format_provider_marker(kind: &str, label: &str, context_id: &str) -> String {
    let clean: String = label
        .chars()
        .map(|ch| match ch {
            '\r' | '\n' | ';' | ']' => ' ',
            _ => ch,
        })
        .collect();
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "[{}: {}; ref={context_id}]",
        kind_display_name(kind),
        escape_composer_context_payload_text(&collapsed)
    )
}

fn collect_occurrences(text: &str) -> Vec<ContextOccurrence> {
    if !text.contains("](coop-context:") {
        return Vec::new();
    }
    let Some(re) = context_link_regex() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for caps in re.captures_iter(text) {
        let (Some(full), Some(label_m), Some(href_m)) = (caps.get(0), caps.get(2), caps.get(3))
        else {
            continue;
        };
        let Some((kind, context_id)) = parse_composer_context_href(href_m.as_str()) else {
            continue;
        };
        out.push(ContextOccurrence {
            kind: kind.to_owned(),
            context_id: context_id.to_owned(),
            label: sanitize_composer_context_label(label_m.as_str(), kind),
            start: full.start(),
            end: full.end(),
        });
    }
    out
}

fn index_context_records(context: Option<&Value>) -> HashMap<String, Option<IndexedRecord>> {
    let mut map: HashMap<String, Option<IndexedRecord>> = HashMap::new();
    let Some(ctx_obj) = context.and_then(Value::as_object) else {
        return map;
    };
    if ctx_obj.get("version").and_then(Value::as_u64) != Some(1) {
        return map;
    }
    let Some(records) = ctx_obj.get("records").and_then(Value::as_array) else {
        return map;
    };
    if records.len() > COMPOSER_CONTEXT_MAX_RECORDS {
        return map;
    }
    let serialized_len = serde_json::to_string(records)
        .ok()
        .map_or(usize::MAX, |s| s.chars().count());
    if serialized_len > COMPOSER_CONTEXT_MAX_SERIALIZED_CHARS {
        return map;
    }

    for rec in records {
        let Some(rec_obj) = rec.as_object() else {
            continue;
        };
        let Some(context_id) = rec_obj
            .get("contextId")
            .and_then(Value::as_str)
            .filter(|id| is_valid_context_id(id))
        else {
            continue;
        };
        if map.contains_key(context_id) {
            map.insert(context_id.to_owned(), None);
            continue;
        }
        if rec_obj
            .get("version")
            .is_some_and(|v| v.as_u64() != Some(1))
        {
            continue;
        }
        let Some(kind) = rec_obj
            .get("kind")
            .and_then(Value::as_str)
            .filter(|k| is_valid_context_kind(k))
        else {
            continue;
        };
        if let Some(body) = format_record_payload(kind, rec_obj) {
            map.insert(
                context_id.to_owned(),
                Some(IndexedRecord {
                    kind: kind.to_owned(),
                    body,
                }),
            );
        }
    }
    map
}

pub fn project_composer_context_for_provider(text: &str, context: Option<&Value>) -> String {
    let occurrences = collect_occurrences(text);
    if occurrences.is_empty() {
        return expand_assistant_citations_raw(text);
    }
    let records_by_id = index_context_records(context);
    let mut replaced = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for occ in &occurrences {
        replaced.push_str(&text[cursor..occ.start]);
        let eff_kind = records_by_id
            .get(&occ.context_id)
            .and_then(|opt| opt.as_ref())
            .map_or(occ.kind.as_str(), |rec| rec.kind.as_str());
        replaced.push_str(&format_provider_marker(
            eff_kind,
            &occ.label,
            &occ.context_id,
        ));
        cursor = occ.end;
    }
    replaced.push_str(&text[cursor..]);
    let body = expand_assistant_citations_raw(&replaced);

    let mut seen: HashSet<&str> = HashSet::new();
    let mut entries = Vec::new();
    for occ in &occurrences {
        if !seen.insert(occ.context_id.as_str()) {
            continue;
        }
        let indexed = records_by_id
            .get(&occ.context_id)
            .and_then(|opt| opt.as_ref());
        let eff_kind = indexed.map_or(occ.kind.as_str(), |rec| rec.kind.as_str());
        entries.push(format_envelope_entry(
            eff_kind,
            &occ.context_id,
            indexed.map(|rec| rec.body.as_str()),
        ));
    }
    wrap_context_envelope(&body, &entries)
}

fn field_str<'a>(obj: &'a Map<String, Value>, camel: &str, snake: &str) -> Option<&'a str> {
    obj.get(camel)
        .or_else(|| obj.get(snake))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

pub fn with_message_sender_note(text: &str, message: &Value) -> String {
    if leading_command_regex().is_some_and(|re| re.is_match(text)) {
        return text.to_owned();
    }
    let Some(obj) = message.as_object() else {
        return text.to_owned();
    };
    let created_by = field_str(obj, "createdBy", "created_by");
    let creation_source = field_str(obj, "creationSource", "creation_source");
    let is_user = created_by == Some("user");
    let is_agent = created_by == Some("agent");

    let linked = obj
        .get("linkedSender")
        .or_else(|| obj.get("linked_sender"))
        .and_then(Value::as_object)
        .and_then(|ls| {
            let tid = field_str(ls, "threadId", "thread_id")?;
            let eid = field_str(ls, "environmentId", "environment_id")?;
            Some((tid, eid))
        });
    let sender_thread = field_str(obj, "senderThreadId", "sender_thread_id");
    let scheduled_task = field_str(obj, "scheduledTaskId", "scheduled_task_id");

    let note = if !is_user && let Some((tid, eid)) = linked {
        Some(format!(
            "[Co-op Code: the agent in Co-op Code thread {} on linked environment {} sent this message, not the user.]",
            json_string(tid),
            json_string(eid)
        ))
    } else if !is_user && let Some(tid) = sender_thread {
        Some(format!(
            "[Co-op Code: the agent in Co-op Code thread {} sent this message, not the user.]",
            json_string(tid)
        ))
    } else if let Some(task_id) = scheduled_task {
        Some(format!(
            "[Co-op Code: scheduled task {} sent this prompt, not the user typing in this chat.]",
            json_string(task_id)
        ))
    } else if is_agent && creation_source == Some("mcp") {
        Some(String::from(
            "[Co-op Code: this message came through Co-op Code's tools, not from the user typing in this chat.]",
        ))
    } else if is_agent && creation_source == Some("server") {
        Some(String::from(
            "[Co-op Code: this message came from Co-op Code, not from the user typing in this chat.]",
        ))
    } else {
        None
    };

    match note {
        None => text.to_owned(),
        Some(n) if text.is_empty() => n,
        Some(n) => format!("{n}\n\n{text}"),
    }
}
