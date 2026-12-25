//! @layer L3
//! @purpose `<stateDir>/keybindings.json` loader, shortcut/when-AST compiler, and atomic upsert/remove persistence
//! @invariants Wire parity with `packages/contracts/src/keybindings.ts` (`ResolvedKeybindingRule`); zero unwrap/expect/todo; <= 600 LOC
//! @public-surface KeybindingsSnapshot, load_keybindings_snapshot, upsert_keybinding_file, remove_keybinding_file

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::GatewayError;
use crate::settings_secrets::persist_json_atomic_safe;

const MAX_KEYBINDINGS_COUNT: usize = 256;
const MAX_WHEN_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub struct KeybindingsSnapshot {
    pub keybindings: Vec<Value>,
    pub issues: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WhenToken {
    Ident(String),
    Not,
    And,
    Or,
    LParen,
    RParen,
}

fn normalize_key_token(token: &str) -> &str {
    match token {
        "space" => " ",
        "esc" => "escape",
        other => other,
    }
}

pub fn parse_keybinding_shortcut(raw: &str) -> Option<Value> {
    let lower = raw.to_ascii_lowercase();
    let mut tokens: Vec<&str> = lower.split('+').map(str::trim).collect();
    let mut trailing_empty = 0usize;
    while tokens.last() == Some(&"") {
        trailing_empty += 1;
        tokens.pop();
    }
    if trailing_empty > 0 {
        tokens.push("+");
    }
    if tokens.is_empty() || tokens.iter().any(|t| t.is_empty()) {
        return None;
    }
    let mut key: Option<String> = None;
    let (mut meta_key, mut ctrl_key, mut shift_key, mut alt_key, mut mod_key) =
        (false, false, false, false, false);
    for token in tokens {
        match token {
            "cmd" | "meta" => meta_key = true,
            "ctrl" | "control" => ctrl_key = true,
            "shift" => shift_key = true,
            "alt" | "option" => alt_key = true,
            "mod" => mod_key = true,
            other => {
                if key.is_some() {
                    return None;
                }
                key = Some(normalize_key_token(other).to_owned());
            }
        }
    }
    let key = key?;
    Some(json!({
        "key": key,
        "metaKey": meta_key,
        "ctrlKey": ctrl_key,
        "shiftKey": shift_key,
        "altKey": alt_key,
        "modKey": mod_key,
    }))
}

fn tokenize_when(expr: &str) -> Option<Vec<WhenToken>> {
    let bytes = expr.as_bytes();
    let mut idx = 0usize;
    let mut out = Vec::new();
    while idx < bytes.len() {
        let ch = bytes[idx];
        if ch.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        if expr[idx..].starts_with("&&") {
            out.push(WhenToken::And);
            idx += 2;
            continue;
        }
        if expr[idx..].starts_with("||") {
            out.push(WhenToken::Or);
            idx += 2;
            continue;
        }
        match ch {
            b'!' => { out.push(WhenToken::Not); idx += 1; }
            b'(' => { out.push(WhenToken::LParen); idx += 1; }
            b')' => { out.push(WhenToken::RParen); idx += 1; }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' => {
                let start = idx;
                idx += 1;
                while idx < bytes.len()
                    && (bytes[idx].is_ascii_alphanumeric()
                        || matches!(bytes[idx], b'_' | b'.' | b'-'))
                {
                    idx += 1;
                }
                out.push(WhenToken::Ident(expr[start..idx].to_owned()));
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

struct WhenParser<'a> {
    tokens: &'a [WhenToken],
    pos: usize,
}

impl<'a> WhenParser<'a> {
    fn parse_or(&mut self, depth: usize) -> Option<Value> {
        let mut left = self.parse_and(depth)?;
        while self.tokens.get(self.pos) == Some(&WhenToken::Or) {
            self.pos += 1;
            let right = self.parse_and(depth)?;
            left = json!({ "type": "or", "left": left, "right": right });
        }
        Some(left)
    }

    fn parse_and(&mut self, depth: usize) -> Option<Value> {
        let mut left = self.parse_unary(depth)?;
        while self.tokens.get(self.pos) == Some(&WhenToken::And) {
            self.pos += 1;
            let right = self.parse_unary(depth)?;
            left = json!({ "type": "and", "left": left, "right": right });
        }
        Some(left)
    }

    fn parse_unary(&mut self, depth: usize) -> Option<Value> {
        let mut nots = 0usize;
        while self.tokens.get(self.pos) == Some(&WhenToken::Not) {
            self.pos += 1;
            nots += 1;
            if nots > MAX_WHEN_DEPTH {
                return None;
            }
        }
        let mut node = self.parse_primary(depth)?;
        for _ in 0..nots {
            node = json!({ "type": "not", "node": node });
        }
        Some(node)
    }

    fn parse_primary(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_WHEN_DEPTH {
            return None;
        }
        match self.tokens.get(self.pos)? {
            WhenToken::Ident(name) => {
                self.pos += 1;
                Some(json!({ "type": "identifier", "name": name }))
            }
            WhenToken::LParen => {
                self.pos += 1;
                let inner = self.parse_or(depth + 1)?;
                if self.tokens.get(self.pos) != Some(&WhenToken::RParen) {
                    return None;
                }
                self.pos += 1;
                Some(inner)
            }
            _ => None,
        }
    }
}

pub fn parse_keybinding_when(expr: &str) -> Option<Value> {
    let tokens = tokenize_when(expr)?;
    let mut parser = WhenParser {
        tokens: &tokens,
        pos: 0,
    };
    let ast = parser.parse_or(0)?;
    (parser.pos == tokens.len()).then_some(ast)
}

fn compile_raw_rule(raw: &Value) -> Option<Value> {
    let key = raw.get("key").and_then(Value::as_str)?.trim();
    let command = raw.get("command").and_then(Value::as_str)?.trim();
    if key.is_empty() || command.is_empty() {
        return None;
    }
    let shortcut = parse_keybinding_shortcut(key)?;
    if let Some(when_str) = raw.get("when").and_then(Value::as_str).map(str::trim)
        && !when_str.is_empty()
    {
        let when_ast = parse_keybinding_when(when_str)?;
        return Some(json!({
            "command": command,
            "shortcut": shortcut,
            "whenAst": when_ast,
        }));
    }
    Some(json!({
        "command": command,
        "shortcut": shortcut,
    }))
}

fn keybindings_path(home_dir: &Path) -> std::path::PathBuf {
    home_dir.join("userdata").join("keybindings.json")
}

pub fn load_keybindings_snapshot(home_dir: &Path) -> KeybindingsSnapshot {
    let path = keybindings_path(home_dir);
    let raw_text = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return KeybindingsSnapshot {
                keybindings: Vec::new(),
                issues: Vec::new(),
            };
        }
        Err(err) => {
            return KeybindingsSnapshot {
                keybindings: Vec::new(),
                issues: vec![json!({
                    "kind": "keybindings.malformed-config",
                    "message": format!("failed to read keybindings.json: {err}"),
                })],
            };
        }
    };
    let parsed: Value = match serde_json::from_str(&raw_text) {
        Ok(v) => v,
        Err(err) => {
            return KeybindingsSnapshot {
                keybindings: Vec::new(),
                issues: vec![json!({
                    "kind": "keybindings.malformed-config",
                    "message": format!("invalid keybindings.json: {err}"),
                })],
            };
        }
    };
    let Some(arr) = parsed.as_array() else {
        return KeybindingsSnapshot {
            keybindings: Vec::new(),
            issues: vec![json!({
                "kind": "keybindings.malformed-config",
                "message": "keybindings.json root must be an array",
            })],
        };
    };
    let mut keybindings = Vec::new();
    let mut issues = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        if let Some(compiled) = compile_raw_rule(item) {
            keybindings.push(compiled);
        } else {
            issues.push(json!({
                "kind": "keybindings.invalid-entry",
                "message": format!("invalid keybinding entry at index {idx}"),
            }));
        }
    }
    if keybindings.len() > MAX_KEYBINDINGS_COUNT {
        let drop_count = keybindings.len() - MAX_KEYBINDINGS_COUNT;
        keybindings.drain(0..drop_count);
    }
    KeybindingsSnapshot { keybindings, issues }
}

fn read_raw_keybinding_rules(home_dir: &Path) -> Result<Vec<Value>, GatewayError> {
    let path = keybindings_path(home_dir);
    match fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .ok_or_else(|| GatewayError::BadRequest {
                reason: String::from("keybindings.json is malformed"),
            }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(GatewayError::Internal {
            reason: format!("read keybindings.json: {err}"),
        }),
    }
}

fn rule_identity(rule: &Value) -> Option<(String, String, Option<String>)> {
    let cmd = rule.get("command").and_then(Value::as_str)?.trim().to_owned();
    let key = rule
        .get("key")
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    let when = rule
        .get("when")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    Some((cmd, key, when))
}

pub fn upsert_keybinding_file(
    home_dir: &Path,
    payload: &Value,
) -> Result<KeybindingsSnapshot, GatewayError> {
    let key = payload
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::BadRequest {
            reason: String::from("missing keybinding `key`"),
        })?;
    let command = payload
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::BadRequest {
            reason: String::from("missing keybinding `command`"),
        })?;
    let when = payload
        .get("when")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut new_rule = json!({ "key": key, "command": command });
    if let (Some(w), Some(obj)) = (when, new_rule.as_object_mut()) {
        obj.insert(String::from("when"), Value::String(w.to_owned()));
    }
    if compile_raw_rule(&new_rule).is_none() {
        return Err(GatewayError::BadRequest {
            reason: String::from("invalid keybinding shortcut or when expression"),
        });
    }
    let mut rules = read_raw_keybinding_rules(home_dir)?;
    if let Some(target) = payload.get("replace").and_then(rule_identity) {
        rules.retain(|r| rule_identity(r).as_ref() != Some(&target));
    }
    let new_id = rule_identity(&new_rule);
    rules.retain(|r| rule_identity(r) != new_id);
    rules.push(new_rule);
    if rules.len() > MAX_KEYBINDINGS_COUNT {
        let drop_n = rules.len() - MAX_KEYBINDINGS_COUNT;
        rules.drain(0..drop_n);
    }
    persist_json_atomic_safe(&keybindings_path(home_dir), &Value::Array(rules))?;
    Ok(load_keybindings_snapshot(home_dir))
}

pub fn remove_keybinding_file(
    home_dir: &Path,
    payload: &Value,
) -> Result<KeybindingsSnapshot, GatewayError> {
    let target = rule_identity(payload).ok_or_else(|| GatewayError::BadRequest {
        reason: String::from("missing keybinding `key` or `command` to remove"),
    })?;
    let mut rules = read_raw_keybinding_rules(home_dir)?;
    rules.retain(|r| rule_identity(r).as_ref() != Some(&target));
    persist_json_atomic_safe(&keybindings_path(home_dir), &Value::Array(rules))?;
    Ok(load_keybindings_snapshot(home_dir))
}
