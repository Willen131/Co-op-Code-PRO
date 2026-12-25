//! Check Cargo dependencies and CMake target boundaries against the approved graph.
use crate::{Error, Result, read, root};
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, env, path::Path, process::Command};

pub(super) const LAYERS: &[&[&str]] = &[
    &["coop-primitives", "coop-contracts"],
    &[
        "coop-sqlite",
        "coop-vcs",
        "coop-pty",
        "coop-process-guard",
        "coop-sys-telemetry",
        "coop-ffi-speech",
        "coop-ffi-desktop-os",
    ],
    &[
        "coop-preview-protocol",
        "coop-orchestrator",
        "coop-context-diet",
        "coop-sandbox",
        "coop-mcp",
        "coop-scm",
        "coop-provider-core",
        "coop-provider-claude",
        "coop-provider-cursor",
        "coop-provider-muse",
        "coop-provider-codex",
        "coop-provider-acp",
        "coop-provider-rpc-http",
    ],
    &[
        "coop-server-runtime",
        "coop-server-gateway",
        "coop-preview-engine",
        "coop-extension-mgr",
    ],
    &["coop-server", "coop-desktop"],
];

fn layer(name: &str) -> Option<usize> {
    LAYERS.iter().position(|names| names.contains(&name))
}

fn manifest(name: &str) -> String {
    let folder = if layer(name) == Some(4) {
        "bins"
    } else {
        "crates"
    };
    format!("core/{folder}/{name}/Cargo.toml")
}

type Edges = BTreeSet<(String, String)>;

pub(super) fn edges(data: &str) -> Result<Edges> {
    let mut edges = Edges::new();
    let mut rows = data.lines();
    if rows.next() != Some("source\tlayer\tdependency\tdependency_layer\tsection\tmanifest") {
        return Err(Error::Check("invalid rust-edges.tsv header".into()));
    }
    for row in rows {
        let fields = row.split('\t').collect::<Vec<_>>();
        let &[from, src, to, dst, "dependencies", path] = fields.as_slice() else {
            return Err(Error::Check(format!("invalid rust-edges.tsv row: {row}")));
        };
        let (Some(a), Some(b)) = (layer(from), layer(to)) else {
            return Err(Error::Check(format!("unmapped crate: {row}")));
        };
        let peer = matches!(
            (from, to),
            ("coop-contracts", "coop-primitives") | ("coop-server-gateway", "coop-server-runtime")
        ) || (from.starts_with("coop-provider-")
            && from != to
            && to == "coop-provider-core");
        if src != format!("L{a}")
            || dst != format!("L{b}")
            || path != manifest(from)
            || b > a
            || (a == b && !peer)
            || !edges.insert((from.into(), to.into()))
        {
            return Err(Error::Check(format!(
                "invalid or duplicate rust-edges.tsv edge: {row}"
            )));
        }
    }
    if edges.is_empty() {
        return Err(Error::Check("empty rust-edges.tsv".into()));
    }
    edges.insert(("coop-contracts".into(), "coop-primitives".into()));
    Ok(edges)
}

pub(super) fn dependency(allowed: &Edges, from: &str, dep: &Value) -> Result<()> {
    let to = dep["name"]
        .as_str()
        .ok_or_else(|| Error::Check(format!("{from}: missing dependency name")))?;
    let internal = layer(to).is_some();
    let permitted = if from == "xtask" {
        matches!(
            to,
            "base64"
                | "ed25519-dalek"
                | "rand"
                | "serde_json"
                | "regex"
                | "thiserror"
                | "rusqlite"
                | "sha2"
                | "sysinfo"
                | "tar"
                | "zstd"
        )
    } else if internal {
        dep["kind"].is_null() && allowed.contains(&(from.into(), to.into()))
    } else if layer(from) == Some(0) {
        matches!(to, "serde" | "serde_json" | "thiserror" | "bytes" | "sha2")
    } else {
        to != "xtask" && !to.starts_with("coop-") && dep["path"].is_null()
    };
    if !permitted {
        return Err(Error::Check(format!(
            "unapproved dependency {from} -> {to} (kind: {})",
            dep["kind"]
        )));
    }
    Ok(())
}

pub(super) fn headless(graph: &Edges) -> Result<()> {
    let mut pending = vec!["coop-server", "coop-server-runtime", "coop-server-gateway"];
    let mut seen = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !seen.insert(name) {
            continue;
        }
        for (_, to) in graph.iter().filter(|(from, _)| from == name) {
            if matches!(
                to.as_str(),
                "coop-ffi-desktop-os"
                    | "coop-preview-engine"
                    | "coop-extension-mgr"
                    | "tauri"
                    | "wry"
            ) {
                return Err(Error::Check(format!(
                    "headless server reaches desktop dependency via {name} -> {to}"
                )));
            }
            if layer(to).is_some() {
                pending.push(to);
            }
        }
    }
    Ok(())
}

fn workspace(meta: &Value, allowed: &Edges) -> Result<()> {
    let packages = meta["packages"]
        .as_array()
        .ok_or_else(|| Error::Check("missing Cargo packages".into()))?;
    let mut expected = LAYERS
        .iter()
        .flat_map(|names| names.iter().copied())
        .chain(["xtask"])
        .collect::<BTreeSet<_>>();
    let mut errors = vec![];
    let mut graph = Edges::new();
    for pkg in packages {
        let name = pkg["name"].as_str().unwrap_or_default();
        if !expected.remove(name) {
            errors.push(format!("unmapped or duplicate workspace crate: {name}"));
            continue;
        }
        let path = if name == "xtask" {
            "core/xtask/Cargo.toml".into()
        } else {
            manifest(name)
        };
        if Path::new(pkg["manifest_path"].as_str().unwrap_or_default()) != root().join(&path) {
            errors.push(format!("{name}: expected {path}"));
        }
        for dep in pkg["dependencies"]
            .as_array()
            .ok_or_else(|| Error::Check(format!("{name}: missing dependencies")))?
        {
            if let Err(e) = dependency(allowed, name, dep) {
                errors.push(e.to_string());
            }
            if let Some(to) = dep["name"].as_str() {
                graph.insert((name.into(), to.into()));
            }
            if let Some(to) = dep["name"].as_str().filter(|to| layer(to).is_some()) {
                let dir = Path::new(dep["path"].as_str().unwrap_or_default());
                if dir.join("Cargo.toml") != root().join(manifest(to)) {
                    errors.push(format!(
                        "{name}: {to} must resolve to its workspace directory"
                    ));
                }
            }
        }
    }
    for name in expected {
        errors.push(format!("missing workspace crate: {name}"));
    }
    if let Err(e) = headless(&graph) {
        errors.push(e.to_string());
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::Check(errors.join("\n")))
    }
}

fn modules() -> Result<()> {
    let map = read("CODEBASE_MAP.md")?;
    for (base, names) in [
        (
            "core/crates",
            LAYERS[..4]
                .iter()
                .flat_map(|l| l.iter().copied())
                .collect::<Vec<_>>(),
        ),
        ("core/bins", LAYERS[4].to_vec()),
        (
            "native-cpp",
            vec!["os-capture", "media-recorder", "speech-engine"],
        ),
        ("extensions", vec!["embedded-browser-cef"]),
    ] {
        let mut actual = vec![];
        for item in std::fs::read_dir(root().join(base))? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            if !item.file_type()?.is_dir()
                || name.starts_with('.')
                || matches!(name.as_str(), "target" | "build")
            {
                continue;
            }
            if !map.contains(&format!("{base}/{name}")) {
                return Err(Error::Check(format!(
                    "CODEBASE_MAP.md missing {base}/{name}"
                )));
            }
            actual.push(name);
        }
        crate::contracts::compare(base, names, actual)?;
    }
    Ok(())
}

fn cmake() -> Result<()> {
    let audit = read("docs/architecture-audit/cmake.tsv")?;
    let call = Regex::new(
        r"(?i)\b(add_subdirectory|add_library|add_executable|find_package|target_link_libraries)\s*\(([^)]*)\)",
    )?;
    for file in [
        "CMakeLists.txt",
        "native-cpp/os-capture/CMakeLists.txt",
        "native-cpp/media-recorder/CMakeLists.txt",
        "native-cpp/speech-engine/CMakeLists.txt",
        "extensions/embedded-browser-cef/CMakeLists.txt",
    ] {
        let mut expected = vec![];
        for line in audit.lines().skip(1) {
            let cells = line.split('\t').collect::<Vec<_>>();
            let &[site, op, args] = cells.as_slice() else {
                return Err(Error::Check(format!("invalid cmake.tsv row: {line}")));
            };
            if site.split(':').next() == Some(file) {
                let args = args
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(args)
                    .replace("\"\"", "\"");
                expected.push(format!("{op}({args})"));
            }
        }
        let text = read(file)?
            .lines()
            .map(|l| l.split('#').next().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        if !file.starts_with("extensions/")
            && (text.contains("extensions/") || text.contains("embedded-browser-cef"))
        {
            return Err(Error::Check(format!("{file}: CEF must remain isolated")));
        }
        let actual = call.captures_iter(&text).map(|c| {
            let args = c[2].split_whitespace().collect::<Vec<_>>().join(" ");
            format!("{}({args})", c[1].to_ascii_lowercase())
        });
        crate::contracts::compare(file, expected, actual)?;
    }
    Ok(())
}

pub(super) fn check(hygiene: bool) -> Result<()> {
    let allowed = edges(&read("docs/architecture-audit/rust-edges.tsv")?)?;
    let output = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(root())
        .output()?;
    if !output.status.success() {
        return Err(Error::Check(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    workspace(&serde_json::from_slice(&output.stdout)?, &allowed)?;
    modules()?;
    cmake()?;
    if hygiene {
        crate::arch_hygiene::check()?;
        println!("arch: L0–L4 workspace dependencies, CMake targets and source hygiene match policy");
    } else {
        println!("arch: L0–L4 workspace dependencies and CMake targets match policy");
    }
    Ok(())
}
