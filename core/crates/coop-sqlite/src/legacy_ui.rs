//! Rebuild renderer preferences from known fields. Never forward an entire persisted store.
use serde_json::{Map, Value, json};

pub const LEGACY_LOCAL_STORAGE_ALLOWLIST: &[&str] = &[
    "coop:ui-state:v1",
    "coop:last-used-project:v1",
    "coop:last-enabled-project-grouping-mode",
    "coop:right-panel-state:v2",
    "coop:theme",
    "coop:theme-appearance-mode",
    "coop:theme-follow-system",
    "coop:theme-halves:v1",
    "coop:typography-advanced",
    "chat_thread_sidebar_width",
    "chat_thread_sidebar_open",
    "coop:sidebar:settled-expanded",
    "coop:sidebar:snoozed-expanded",
    "coop:sidebar:working-expanded",
    "coop.threadDetailsWidth",
    "coop:preview-panel-width",
    "coop:diff-file-tree-width",
    "coop.fileExplorerWidth",
    "coop.fileExplorerOpen",
    "coop.diffFileTreeOpen",
    "coop.pullRequestFileTreeOpen",
    "coop.diffHideTestFiles",
    "coop.renderMarkdown",
    "coop.renderMermaid",
    "coop.renderTable",
    "coop.renderBrowserFile",
];

pub(super) fn sanitize(key: &str, raw: &str) -> Option<String> {
    match key {
        "coop:ui-state:v1" => ui_state(serde_json::from_str(raw).ok()?).map(|v| v.to_string()),
        "coop:right-panel-state:v2" => {
            panels(serde_json::from_str(raw).ok()?).map(|v| v.to_string())
        }
        "coop:last-used-project:v1" => {
            let id = serde_json::from_str::<String>(raw).ok()?;
            scoped_id(&id).then(|| Value::String(id).to_string())
        }
        "coop:last-enabled-project-grouping-mode" => {
            matches!(raw, "repository" | "repository_path").then(|| raw.to_owned())
        }
        "coop:theme" => theme_id(raw).then(|| raw.to_owned()),
        "coop:theme-appearance-mode" => {
            matches!(raw, "light" | "dark" | "system").then(|| raw.to_owned())
        }
        "coop:theme-halves:v1" => {
            let halves = serde_json::from_str::<Value>(raw).ok()?;
            let mut out = Map::new();
            for mode in ["light", "dark"] {
                if let Some(id) = halves
                    .get(mode)
                    .and_then(Value::as_str)
                    .filter(|s| theme_id(s))
                {
                    out.insert(mode.to_owned(), Value::String(id.to_owned()));
                }
            }
            (!out.is_empty()).then(|| Value::Object(out).to_string())
        }
        "chat_thread_sidebar_width"
        | "coop.threadDetailsWidth"
        | "coop:preview-panel-width"
        | "coop:diff-file-tree-width"
        | "coop.fileExplorerWidth" => {
            let width = serde_json::from_str::<f64>(raw).ok()?;
            (1.0..=16384.0).contains(&width).then(|| width.to_string())
        }
        _ if LEGACY_LOCAL_STORAGE_ALLOWLIST.contains(&key) => {
            matches!(raw, "true" | "false").then(|| raw.to_owned())
        }
        _ => None,
    }
}

fn theme_id(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn id_part(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !matches!(s, "__proto__" | "constructor" | "prototype")
}

fn scoped_id(s: &str) -> bool {
    s.split_once(':')
        .is_some_and(|(env, id)| id_part(env) && id_part(id))
}

// projectGrouping.ts uses environment:path, canonical repository keys and a scratch sentinel.
fn project_key(s: &str) -> bool {
    s == "\0no-project"
        || ((1..=1024).contains(&s.len())
            && !matches!(s, "__proto__" | "constructor" | "prototype")
            && !s.contains("://")
            && s.chars()
                .all(|c| c.is_alphanumeric() || " ._:-/\\()[]+".contains(c)))
}

fn ui_state(source: Value) -> Option<Value> {
    let source = source.as_object()?;
    let mut out = Map::new();
    for field in ["projectOrder", "sidebarProjectScopeKeys"] {
        if let Some(items) = source.get(field).and_then(Value::as_array) {
            let keys: Vec<_> = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| project_key(s))
                .collect();
            if !keys.is_empty() {
                out.insert(field.to_owned(), json!(keys));
            }
        }
    }
    if !source.contains_key("sidebarProjectScopeKeys")
        && let Some(scope) = source
            .get("sidebarProjectScopeKey")
            .and_then(Value::as_str)
            .filter(|s| project_key(s))
    {
        out.insert("sidebarProjectScopeKeys".to_owned(), json!([scope]));
    }
    if let Some(expanded) = source.get("projectExpandedById").and_then(Value::as_object) {
        let flags: Map<_, _> = expanded
            .iter()
            .filter(|(key, value)| project_key(key) && value.is_boolean())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !flags.is_empty() {
            out.insert("projectExpandedById".to_owned(), Value::Object(flags));
        }
    }
    if source
        .get("threadChangedFilesExpansionVersion")
        .and_then(Value::as_u64)
        == Some(2)
    {
        let mut threads = Map::new();
        if let Some(records) = source
            .get("threadChangedFilesExpandedById")
            .and_then(Value::as_object)
        {
            for (thread, turns) in records {
                let Some(turns) = turns.as_object().filter(|_| scoped_id(thread)) else {
                    continue;
                };
                let flags: Map<_, _> = turns
                    .iter()
                    .filter(|(key, value)| id_part(key) && value.is_boolean())
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                if !flags.is_empty() {
                    threads.insert(thread.clone(), Value::Object(flags));
                }
            }
        }
        if !threads.is_empty() {
            out.insert("threadChangedFilesExpansionVersion".to_owned(), json!(2));
            out.insert(
                "threadChangedFilesExpandedById".to_owned(),
                Value::Object(threads),
            );
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn panels(source: Value) -> Option<Value> {
    if source.get("version")?.as_u64()? != 15 {
        return None;
    }
    let state = source.get("state")?;
    let mut by_thread = Map::new();
    let mut visibility = Map::new();
    for (thread, panel) in state.get("byThreadKey")?.as_object()? {
        let Some(surfaces) = panel
            .get("surfaces")
            .and_then(Value::as_array)
            .filter(|_| scoped_id(thread))
        else {
            continue;
        };
        let mut tabs = Vec::new();
        for surface in surfaces {
            let Some(kind @ ("diff" | "files")) = surface.get("kind").and_then(Value::as_str)
            else {
                continue;
            };
            let tab = json!({"id":kind, "kind":kind});
            if surface.get("id").and_then(Value::as_str) == Some(kind) && !tabs.contains(&tab) {
                tabs.push(tab);
            }
        }
        if tabs.is_empty() {
            continue;
        }
        let active = panel
            .get("activeSurfaceId")
            .and_then(Value::as_str)
            .filter(|id| tabs.iter().any(|tab| tab["id"].as_str() == Some(*id)));
        let open = active.is_some() && panel.get("isOpen").and_then(Value::as_bool) == Some(true);
        by_thread.insert(
            thread.clone(),
            json!({"surfaces": tabs, "isOpen": open, "activeSurfaceId": active}),
        );
        if state["threadPanelVisibilityByThreadKey"][thread.as_str()]["inlineOpen"] == true {
            visibility.insert(
                thread.clone(),
                json!({"inlineOpen": true, "popoverOpen": false}),
            );
        }
    }
    (!by_thread.is_empty()).then(|| {
        json!({
            "version": 15,
            "state": {"byThreadKey": by_thread, "threadPanelVisibilityByThreadKey": visibility}
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_state_only_retains_plain_layout() -> Result<(), Box<dyn std::error::Error>> {
        let raw = json!({"version":15,"state":{
            "byThreadKey":{"env:t":{"isOpen":true,"activeSurfaceId":"browser:new","surfaces":[
                {"id":"files","kind":"files","folderTrail":"excluded"},
                {"id":"browser:new","kind":"preview"},
                {"id":"files","kind":"files"}
            ]}},
            "threadPanelVisibilityByThreadKey":{"env:t":{"inlineOpen":true,"other":"excluded"}}
        }});
        let filtered =
            sanitize("coop:right-panel-state:v2", &raw.to_string()).ok_or("missing layout")?;
        assert_eq!(
            serde_json::from_str::<Value>(&filtered)?,
            json!({"version":15,"state":{
                "byThreadKey":{"env:t":{"isOpen":false,"activeSurfaceId":null,"surfaces":[{"id":"files","kind":"files"}]}},
                "threadPanelVisibilityByThreadKey":{"env:t":{"inlineOpen":true,"popoverOpen":false}}
            }})
        );
        Ok(())
    }
}
