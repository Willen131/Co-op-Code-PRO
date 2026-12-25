//! Check generated method names and registered HTTP routes against audit records.
use crate::{Error, Result, read};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn compare(
    label: &str,
    expected: impl IntoIterator<Item = impl AsRef<str>>,
    actual: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<()> {
    fn unique(
        label: &str,
        values: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<BTreeSet<String>> {
        let mut set = BTreeSet::new();
        for item in values {
            let value = item.as_ref();
            if value.trim().is_empty() || !set.insert(value.to_owned()) {
                return Err(Error::Check(format!(
                    "{label}: empty or duplicate entry {value:?}"
                )));
            }
        }
        if set.is_empty() {
            return Err(Error::Check(format!("{label}: no entries")));
        }
        Ok(set)
    }
    let expected = unique(label, expected)?;
    let actual = unique(label, actual)?;
    if expected != actual {
        return Err(Error::Check(format!(
            "{label}: missing {:?}, unexpected {:?}",
            &expected - &actual,
            &actual - &expected
        )));
    }
    Ok(())
}

fn audit(name: &str, header: &str) -> Result<Vec<String>> {
    let data = read(&format!("docs/architecture-audit/{name}.tsv"))?;
    let mut lines = data.lines();
    if lines.next().and_then(|l| l.split('\t').next()) != Some(header) {
        return Err(Error::Check(format!("{name}: invalid audit header")));
    }
    Ok(lines
        .map(|l| l.split('\t').next().unwrap_or_default().to_owned())
        .collect())
}

fn array<'a>(source: &'a str, name: &str) -> Result<&'a str> {
    source
        .split_once(&format!("pub const {name}:"))
        .and_then(|(_, s)| s.split_once("= &["))
        .and_then(|(_, s)| s.split_once("];"))
        .map(|(s, _)| s)
        .ok_or_else(|| Error::Check(format!("missing array {name}")))
}

fn values(object: &Value) -> Result<Vec<&str>> {
    object
        .as_object()
        .ok_or_else(|| Error::Check("missing contract IR mapping".into()))?
        .values()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| Error::Check("invalid contract IR value".into()))
        })
        .collect()
}

fn constants(source: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    let re = Regex::new(r#"(?m)^\s*pub const (\w+):\s*&str\s*=\s*"([^"]+)";"#)?;
    for c in re.captures_iter(source) {
        if map.insert(c[1].to_string(), c[2].to_string()).is_some() {
            return Err(Error::Check(format!("duplicate constant {}", &c[1])));
        }
    }
    Ok(map)
}

pub(super) fn routes(source: &str, defs: &str) -> Result<Vec<String>> {
    let paths = constants(defs)?;
    let route = Regex::new(r#"\.route\(\s*("[^"]+"|\w+)\s*,\s*((?:\.?\w+\(\w+\)\s*)+),?\s*\)"#)?;
    let method = Regex::new(r"(\w+)\(")?;
    let param = Regex::new(r"\{(\w+)\}")?;
    let source = source
        .lines()
        .filter(|s| !s.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut result = vec![];
    let mut count = 0;
    for c in route.captures_iter(&source) {
        count += 1;
        let path = if c[1].starts_with('"') {
            c[1].trim_matches('"')
        } else {
            paths
                .get(&c[1])
                .ok_or_else(|| Error::Check(format!("unresolved route {}", &c[1])))?
        };
        let path = param.replace_all(path, ":$1");
        for m in method.captures_iter(&c[2]) {
            result.push(format!("{} {path}", m[1].to_ascii_uppercase()));
        }
    }
    if count != source.matches(".route(").count() {
        return Err(Error::Check(
            "unsupported route registration in http_routes.rs".into(),
        ));
    }
    if source.contains(".fallback(spa_fallback_handler)") {
        result.push("GET *".into());
    }
    Ok(result)
}

fn http(ir: &Value) -> Result<()> {
    let generated = read("core/crates/coop-contracts/src/generated/http_routes.rs")?;
    let spec = Regex::new(
        r#"HttpRouteSpec\s*\{\s*method:\s*"(\w+)",\s*name:\s*"([^"]+)",\s*path:\s*"([^"]+)",?\s*\}"#,
    )?;
    let table = ir["routes"]
        .as_array()
        .ok_or_else(|| Error::Check("missing HTTP IR".into()))?;
    compare(
        "HTTP generated routes",
        table
            .iter()
            .map(|r| format!("{} {} {}", r["method"], r["name"], r["path"])),
        spec.captures_iter(&generated)
            .map(|c| format!(r#""{}" "{}" "{}""#, &c[1], &c[2], &c[3])),
    )?;
    compare(
        "mobile paths",
        values(&ir["mobile_paths"])?,
        constants(&generated)?.values(),
    )?;
    let defs = generated + "\n" + &read("core/crates/coop-server-gateway/src/auth_schema.rs")?;
    let actual = routes(
        &read("core/crates/coop-server-gateway/src/http_routes.rs")?,
        &defs,
    )?;
    let data = read("docs/architecture-audit/http.tsv")?;
    let mut expected = vec![];
    let mut gaps = vec![];
    let columns = data
        .lines()
        .next()
        .map_or(0, |header| header.split('\t').count());
    for line in data.lines().skip(1) {
        let cells = line.split('\t').collect::<Vec<_>>();
        if columns < 14 || cells.len() != columns {
            return Err(Error::Check(format!("invalid http.tsv row: {line}")));
        }
        let key = format!("{} {}", cells[0], cells[1]);
        if cells[12] == "no dedicated route" && !actual.contains(&key) {
            gaps.push(key);
        } else {
            expected.push(key);
        }
    }
    compare("HTTP registered routes", &expected, &actual)?;
    for row in table {
        let key = format!(
            "{} {}",
            row["method"].as_str().unwrap_or_default(),
            row["path"].as_str().unwrap_or_default()
        );
        if !actual.contains(&key) {
            return Err(Error::Check(format!("unregistered HTTP contract {key}")));
        }
    }
    println!(
        "contracts: {} HTTP routes, audited gaps: {gaps:?}",
        actual.len()
    );
    Ok(())
}

pub(super) fn check() -> Result<()> {
    let ir: Value =
        serde_json::from_str(&read("core/crates/coop-contracts/ir/contracts-ir.json")?)?;
    let ws = audit("ws", "method")?;
    let methods = read("core/crates/coop-contracts/src/generated/ws_methods.rs")?;
    let mut ir_methods = values(&ir["ws"]["ws_methods"])?;
    ir_methods.extend(values(&ir["ws"]["orchestration_v2_ws_methods"])?);
    compare("WS IR", &ws, ir_methods)?;
    compare("WS constants", &ws, constants(&methods)?.values())?;
    let literals = Regex::new(r#""([^"]+)""#)?;
    compare(
        "ALL_WS_METHODS",
        &ws,
        literals
            .captures_iter(array(&methods, "ALL_WS_METHODS")?)
            .map(|c| c[1].to_string()),
    )?;

    let ipc = audit("ipc", "channel")?;
    let channels = read("core/crates/coop-contracts/src/generated/ipc_channels.rs")?;
    let names = constants(&channels)?;
    compare("IPC IR", &ipc, values(&ir["ipc"]["channels"])?)?;
    compare(
        "IPC constants",
        &ipc,
        names
            .iter()
            .filter(|(k, _)| k.ends_with("_CHANNEL"))
            .map(|(_, v)| v),
    )?;
    compare(
        "ALL_DESKTOP_IPC_CHANNELS",
        &ipc,
        array(&channels, "ALL_DESKTOP_IPC_CHANNELS")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|k| names.get(k).map(String::as_str).unwrap_or(k)),
    )?;

    let mcp = audit("mcp", "tool")?;
    let catalog = read("core/crates/coop-mcp/src/catalog.rs")?;
    let tool = Regex::new(r#"(?m)^\s*tool\(\s*"([^"]+)""#)?;
    compare(
        "MCP catalog",
        &mcp,
        tool.captures_iter(array(&catalog, "BUILTIN_TOOLS")?)
            .map(|c| c[1].to_string()),
    )?;
    http(&ir["http"])?;
    println!(
        "contracts: {} WS methods, {} IPC channels, {} MCP tool names",
        ws.len(),
        ipc.len(),
        mcp.len()
    );
    Ok(())
}
