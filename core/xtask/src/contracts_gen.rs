//! Deterministic contract IR extractor and Rust constant generator.
use crate::{Error, Result, root};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

type StringMap = BTreeMap<String, String>;

struct RpcPermissions {
    auth_scopes: StringMap,
    guarded: StringMap,
    phone_scopes: StringMap,
}

struct HttpRoute {
    method: String,
    name: String,
    path: String,
}

struct OrchestrationTags {
    turn_item_types: Vec<String>,
    domain_event_types: Vec<String>,
    public_command_types: Vec<String>,
    internal_command_types: Vec<String>,
}

fn read_lf(rel_path: &str) -> Result<String> {
    let raw = fs::read_to_string(root().join(rel_path))
        .map_err(|e| Error::Check(format!("{rel_path}: {e}")))?;
    Ok(raw.replace("\r\n", "\n"))
}

// Identifiers are ASCII. Split camel case and the last capital of an
// acronym before a lowercase run without compiling four regexes per RPC.
pub(super) fn to_screaming_snake(name: &str) -> String {
    let mut output = String::with_capacity(name.len());
    let mut previous: Option<u8> = None;
    let mut bytes = name.bytes().peekable();
    while let Some(byte) = bytes.next() {
        if !byte.is_ascii_alphanumeric() {
            previous = None;
            continue;
        }
        let boundary = match previous {
            None => !output.is_empty() || byte.is_ascii_digit(),
            Some(prev) => byte.is_ascii_uppercase()
                && (!prev.is_ascii_uppercase() || bytes.peek().is_some_and(u8::is_ascii_lowercase)),
        };
        if boundary {
            output.push('_');
        }
        output.push(char::from(byte.to_ascii_uppercase()));
        previous = Some(byte);
    }
    output
}

fn extract_ws_methods() -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let rpc = read_lf("packages/contracts/src/rpc.ts")?;
    let ov2 = read_lf("packages/contracts/src/orchestrationV2.ts")?;
    let ws_block = Regex::new(r"(?s)export const WS_METHODS = \{(.*?)\} as const;")?
        .captures(&rpc)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .ok_or_else(|| Error::Check("WS_METHODS block not found in rpc.ts".into()))?;
    let ov2_block =
        Regex::new(r"(?s)export const ORCHESTRATION_V2_WS_METHODS = \{(.*?)\} as const;")?
            .captures(&ov2)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .ok_or_else(|| {
                Error::Check("ORCHESTRATION_V2_WS_METHODS block not found in orchestrationV2.ts".into())
            })?;
    let pair_re = Regex::new(r#"(?m)^\s*(\w+):\s*"([^"]+)""#)?;
    let ws_pairs = pair_re
        .captures_iter(ws_block)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
        .collect();
    let ov2_pairs = pair_re
        .captures_iter(ov2_block)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
        .collect();
    Ok((ws_pairs, ov2_pairs))
}

fn extract_rpc_permissions(ws_methods: &StringMap, ov2_methods: &StringMap) -> Result<RpcPermissions> {
    let auth = read_lf("packages/contracts/src/auth.ts")?;
    let perm = read_lf("packages/contracts/src/clientRpcPermissions.ts")?;
    let scopes: BTreeMap<String, String> =
        Regex::new(r#"(?:export )?const (Auth\w+Scope) = "([^"]+)" as const;"#)?
            .captures_iter(&auth)
            .map(|c| (c[1].to_owned(), c[2].to_owned()))
            .collect();
    let resolve_method = |group: &str, key: &str| -> Result<String> {
        let table = if group == "WS_METHODS" { ws_methods } else { ov2_methods };
        table
            .get(key)
            .cloned()
            .ok_or_else(|| Error::Check(format!("Unknown RPC method ref {group}.{key}")))
    };
    let resolve_scope = |name: &str| -> Result<String> {
        scopes
            .get(name)
            .cloned()
            .ok_or_else(|| Error::Check(format!("Unknown auth scope {name}")))
    };
    let guarded_block =
        Regex::new(r"(?s)export const CLIENT_GUARDED_RPC_SCOPES = \{(.*?)\} as const;")?
            .captures(&perm)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .ok_or_else(|| Error::Check("CLIENT_GUARDED_RPC_SCOPES not found".into()))?;
    let mut guarded = BTreeMap::new();
    for cap in Regex::new(r"\[(WS_METHODS|ORCHESTRATION_V2_WS_METHODS)\.(\w+)\]:\s*(Auth\w+Scope)")?
        .captures_iter(guarded_block)
    {
        guarded.insert(resolve_method(&cap[1], &cap[2])?, resolve_scope(&cap[3])?);
    }
    let phone_block = Regex::new(r"(?s)export function pairedPhoneRpcScope\b.*?\{(.*?)\n\}")?
        .captures(&perm)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .ok_or_else(|| Error::Check("pairedPhoneRpcScope not found".into()))?;
    let case_re = Regex::new(r"case (WS_METHODS|ORCHESTRATION_V2_WS_METHODS)\.(\w+):")?;
    let ret_re = Regex::new(r"return (Auth\w+Scope);")?;
    let mut phone_scopes = BTreeMap::new();
    let mut pending = vec![];
    for line in phone_block.lines() {
        if let Some(cap) = case_re.captures(line) {
            pending.push(resolve_method(&cap[1], &cap[2])?);
        }
        if let Some(cap) = ret_re.captures(line) {
            let scope = resolve_scope(&cap[1])?;
            for method in pending.drain(..) {
                phone_scopes.insert(method, scope.clone());
            }
        }
    }
    Ok(RpcPermissions {
        auth_scopes: scopes,
        guarded,
        phone_scopes,
    })
}

fn extract_ipc_channels() -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let pairs: StringMap =
        serde_json::from_str(&read_lf("packages/contracts/desktopIpcChannels.json")?)?;
    let mut channels = BTreeMap::new();
    let mut sentinels = BTreeMap::new();
    for (k, v) in pairs {
        if k.ends_with("_CHANNEL") != v.starts_with("desktop:") {
            return Err(Error::Check(format!("Invalid IPC channel definition for {k}")));
        }
        if v.starts_with("desktop:") {
            channels.insert(k, v);
        } else {
            sentinels.insert(k, v);
        }
    }
    Ok((channels, sentinels))
}

fn extract_http_routes() -> Result<(Vec<HttpRoute>, BTreeMap<String, String>)> {
    let http_text = read_lf("packages/contracts/src/environmentHttp.ts")?;
    let webhook_path = Regex::new(r#"const WEBHOOK_PATH = "([^"]+)""#)?
        .captures(&http_text)
        .and_then(|c| c.get(1))
        .map_or("/api/hooks/:hookId/:token", |m| m.as_str())
        .to_owned();
    let mut routes: Vec<HttpRoute> =
        Regex::new(r#"HttpApiEndpoint\.(get|post|put|patch|delete)\("([^"]+)",\s*("([^"]+)"|WEBHOOK_PATH)"#)?
            .captures_iter(&http_text)
            .map(|c| HttpRoute {
                method: c[1].to_ascii_uppercase(),
                name: c[2].to_owned(),
                path: c.get(4).map_or_else(|| webhook_path.clone(), |m| m.as_str().to_owned()),
            })
            .collect();
    routes.sort_by(|a, b| (&a.path, &a.method, &a.name).cmp(&(&b.path, &b.method, &b.name)));
    let mob_text = read_lf("packages/contracts/src/mobileAccess.ts")?;
    let mobile_paths = Regex::new(r#"export const (MOBILE_\w+_PATH) = "([^"]+)""#)?
        .captures_iter(&mob_text)
        .map(|c| (c[1].to_owned(), c[2].to_owned()))
        .collect();
    Ok((routes, mobile_paths))
}

fn slice_union_block(lines: &[&str], pattern: &str) -> Result<String> {
    let def_re = Regex::new(pattern)?;
    let start = lines
        .iter()
        .position(|line| def_re.is_match(line))
        .ok_or_else(|| Error::Check(format!("Definition not found: {pattern}")))?;
    let end = (start..lines.len())
        .find(|&idx| lines[idx].starts_with("]);"))
        .ok_or_else(|| Error::Check(format!("Closing ]); not found after line {}", start + 1)))?;
    Ok(lines[start..=end].join("\n"))
}

fn extract_orchestration_tags() -> Result<OrchestrationTags> {
    let text = read_lf("packages/contracts/src/orchestrationV2.ts")?;
    let lines: Vec<&str> = text.lines().collect();
    let lit_any = Regex::new(r#"type:\s*Schema\.Literal\("([^"]+)"\)"#)?;
    let lit_indented = Regex::new(r#"(?m)^    type:\s*Schema\.Literal\("([^"]+)"\)"#)?;
    let mut spread_map = BTreeMap::new();
    for cap in Regex::new(r"(?s)const (OrchestrationV2\w+Fields) = \{(.*?)\} as const;")?
        .captures_iter(&text)
    {
        if let Some(tm) = lit_any.captures(&cap[2]) {
            spread_map.insert(cap[1].to_owned(), tm[1].to_owned());
        }
    }
    let ti_block = slice_union_block(&lines, r"^export const OrchestrationV2TurnItem = Schema\.Union\(\[")?;
    let mut turn_items: BTreeSet<String> = lit_any.captures_iter(&ti_block).map(|c| c[1].to_owned()).collect();
    for cap in Regex::new(r"\.\.\.(OrchestrationV2\w+Fields)")?.captures_iter(&ti_block) {
        if let Some(val) = spread_map.get(&cap[1]) {
            turn_items.insert(val.clone());
        }
    }
    let de_block = slice_union_block(&lines, r"^export const OrchestrationV2DomainEvent = Schema\.Union\(\[")?;
    let mut domain_events: BTreeSet<String> =
        lit_indented.captures_iter(&de_block).map(|c| c[1].to_owned()).collect();
    let str_re = Regex::new(r#""([^"]+)""#)?;
    for cap in Regex::new(r"(?sm)^    type:\s*Schema\.Literals\(\[(.*?)\]\)")?.captures_iter(&de_block) {
        for s in str_re.captures_iter(&cap[1]) {
            domain_events.insert(s[1].to_owned());
        }
    }
    let pub_block = slice_union_block(&lines, r"^export const OrchestrationV2Command = Schema\.Union\(\[")?;
    let pub_cmds: BTreeSet<String> = lit_indented.captures_iter(&pub_block).map(|c| c[1].to_owned()).collect();
    let int_block = slice_union_block(&lines, r"^const OrchestrationV2InternalCommand = Schema\.Union\(\[")?;
    let int_cmds: BTreeSet<String> = lit_indented.captures_iter(&int_block).map(|c| c[1].to_owned()).collect();
    Ok(OrchestrationTags {
        turn_item_types: turn_items.into_iter().collect(),
        domain_event_types: domain_events.into_iter().collect(),
        public_command_types: pub_cmds.into_iter().collect(),
        internal_command_types: int_cmds.into_iter().collect(),
    })
}

const HEADER: &str = "//! Generated by cargo xtask contracts generate; do not edit manually.";

fn map_value(map: &BTreeMap<String, String>) -> Value {
    let mut obj = Map::new();
    for (k, v) in map {
        obj.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(obj)
}

fn emit_ws_methods(
    ws: &BTreeMap<String, String>,
    ov2: &BTreeMap<String, String>,
    guarded: &BTreeMap<String, String>,
    phone: &BTreeMap<String, String>,
) -> String {
    let all: BTreeSet<&str> = ws.values().chain(ov2.values()).map(String::as_str).collect();
    let mut lines = vec![HEADER.to_owned(), String::new()];
    for m in &all {
        lines.push(format!("pub const WS_{}: &str = \"{m}\";", to_screaming_snake(m)));
    }
    lines.push(String::new());
    lines.push("pub const ALL_WS_METHODS: &[&str] = &[".into());
    for m in &all {
        lines.push(format!("    \"{m}\","));
    }
    lines.push("];".into());
    lines.push(String::new());
    lines.push("pub fn client_guarded_rpc_scope(method: &str) -> Option<&'static str> {".into());
    lines.push("    match method {".into());
    for (m, s) in guarded {
        lines.push(format!("        \"{m}\" => Some(\"{s}\"),"));
    }
    lines.push("        _ => None,".into());
    lines.push("    }".into());
    lines.push("}".into());
    lines.push(String::new());
    lines.push("pub fn paired_phone_rpc_scope(method: &str) -> Option<&'static str> {".into());
    lines.push("    match method {".into());
    for (m, s) in phone {
        lines.push(format!("        \"{m}\" => Some(\"{s}\"),"));
    }
    lines.push("        _ => None,".into());
    lines.push("    }".into());
    lines.push("}".into());
    format!("{}\n", lines.join("\n"))
}

fn emit_ipc_channels(channels: &BTreeMap<String, String>, sentinels: &BTreeMap<String, String>) -> String {
    let mut lines = vec![HEADER.to_owned(), String::new()];
    for (k, v) in channels {
        lines.push(format!("pub const {k}: &str = \"{v}\";"));
    }
    lines.push(String::new());
    for (k, v) in sentinels {
        lines.push(format!("pub const {k}: &str = \"{v}\";"));
    }
    lines.push(String::new());
    lines.push("pub const ALL_DESKTOP_IPC_CHANNELS: &[&str] = &[".into());
    for k in channels.keys() {
        lines.push(format!("    {k},"));
    }
    lines.push("];".into());
    format!("{}\n", lines.join("\n"))
}

fn emit_http_routes(routes: &[HttpRoute], mobile_paths: &BTreeMap<String, String>) -> String {
    let mut lines = vec![
        HEADER.to_owned(), String::new(),
        "#[derive(Debug, Clone, Copy, PartialEq, Eq)]".into(),
        "pub struct HttpRouteSpec {".into(),
        "    pub method: &'static str,".into(),
        "    pub name: &'static str,".into(),
        "    pub path: &'static str,".into(),
        "}".into(), String::new(),
    ];
    for (k, v) in mobile_paths {
        lines.push(format!("pub const {k}: &str = \"{v}\";"));
    }
    lines.push(String::new());
    lines.push("pub const HTTP_ROUTES: &[HttpRouteSpec] = &[".into());
    for r in routes {
        lines.push(format!("    HttpRouteSpec {{ method: \"{}\", name: \"{}\", path: \"{}\" }},", r.method, r.name, r.path));
    }
    lines.push("];".into());
    format!("{}\n", lines.join("\n"))
}

fn emit_generated_mod(tags: &OrchestrationTags) -> String {
    let mut lines = vec![
        HEADER.to_owned(), String::new(),
        "pub mod http_routes;".into(), "pub mod ipc_channels;".into(), "pub mod ws_methods;".into(), String::new(),
    ];
    for (name, items) in [
        ("TURN_ITEM_TYPES", &tags.turn_item_types), ("DOMAIN_EVENT_TYPES", &tags.domain_event_types),
        ("PUBLIC_COMMAND_TYPES", &tags.public_command_types), ("INTERNAL_COMMAND_TYPES", &tags.internal_command_types),
    ] {
        lines.push(format!("pub const {name}: &[&str] = &["));
        for item in items { lines.push(format!("    \"{item}\",")); }
        lines.push("];".into());
        lines.push(String::new());
    }
    lines.join("\n")
}

fn write_or_check(rel_path: &str, content: &str, check_only: bool, drifted: &mut Vec<String>) -> Result<()> {
    let path = root().join(rel_path);
    let normalized = content.replace("\r\n", "\n");
    let current = if path.is_file() {
        Some(fs::read_to_string(&path)?.replace("\r\n", "\n"))
    } else {
        None
    };
    if current.as_deref() == Some(normalized.as_str()) {
        return Ok(());
    }
    if check_only {
        drifted.push(rel_path.to_owned());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, normalized.as_bytes())?;
    Ok(())
}

pub(super) fn run(check_only: bool) -> Result<()> {
    let (ws_methods, ov2_methods) = extract_ws_methods()?;
    let perms = extract_rpc_permissions(&ws_methods, &ov2_methods)?;
    let (auth_scopes, guarded, phone_scopes) = (perms.auth_scopes, perms.guarded, perms.phone_scopes);
    let (ipc_channels, ipc_sentinels) = extract_ipc_channels()?;
    let (http_routes, mobile_paths) = extract_http_routes()?;
    let tags = extract_orchestration_tags()?;

    let routes_json: Vec<Value> = http_routes
        .iter()
        .map(|r| json!({ "method": r.method, "name": r.name, "path": r.path }))
        .collect();
    let ir = json!({
        "schemaVersion": 1,
        "ws": {
            "ws_methods": map_value(&ws_methods),
            "orchestration_v2_ws_methods": map_value(&ov2_methods),
        },
        "permissions": {
            "auth_scopes": map_value(&auth_scopes),
            "client_guarded_rpc_scopes": map_value(&guarded),
            "paired_phone_rpc_scopes": map_value(&phone_scopes),
        },
        "ipc": {
            "channels": map_value(&ipc_channels),
            "sentinels": map_value(&ipc_sentinels),
        },
        "http": {
            "routes": routes_json,
            "mobile_paths": map_value(&mobile_paths),
        },
        "orchestration": {
            "turn_item_types": tags.turn_item_types,
            "domain_event_types": tags.domain_event_types,
            "public_command_types": tags.public_command_types,
            "internal_command_types": tags.internal_command_types,
        },
    });
    let ir_text = format!("{}\n", serde_json::to_string_pretty(&ir)?);
    let ws_rs = emit_ws_methods(&ws_methods, &ov2_methods, &guarded, &phone_scopes);
    let ipc_rs = emit_ipc_channels(&ipc_channels, &ipc_sentinels);
    let http_rs = emit_http_routes(&http_routes, &mobile_paths);
    let mod_rs = emit_generated_mod(&tags);

    let mut drifted = vec![];
    for (rel, body) in [
        ("core/crates/coop-contracts/ir/contracts-ir.json", ir_text),
        ("core/crates/coop-contracts/src/generated/ws_methods.rs", ws_rs),
        ("core/crates/coop-contracts/src/generated/ipc_channels.rs", ipc_rs),
        ("core/crates/coop-contracts/src/generated/http_routes.rs", http_rs),
        ("core/crates/coop-contracts/src/generated/mod.rs", mod_rs),
    ] {
        write_or_check(rel, &body, check_only, &mut drifted)?;
    }
    if !drifted.is_empty() {
        return Err(Error::Check(format!(
            "generated contracts are out of date (run `cargo xtask contracts generate`): {}",
            drifted.join(", ")
        )));
    }
    let label = if check_only { "Contracts up to date:" } else { "Generated contracts:" };
    println!(
        "{label} ws={} guarded={} ipc={} http={} turn_items={} events={} cmds={}+{}",
        ws_methods.len() + ov2_methods.len(),
        guarded.len(),
        ipc_channels.len(),
        http_routes.len(),
        tags.turn_item_types.len(),
        tags.domain_event_types.len(),
        tags.public_command_types.len(),
        tags.internal_command_types.len(),
    );
    Ok(())
}
