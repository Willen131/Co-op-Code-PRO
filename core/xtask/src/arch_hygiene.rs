//! Source-hygiene checks migrated from scripts/verify-arch-dag.py and expanded.
use crate::{
    Error, Result,
    arch::LAYERS,
    arch_lex::{scan_lex, strip_rust_cfg_test},
    root,
};
use regex::Regex;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

const FORBIDDEN_ALLOW_LINTS: &[&str] = &[
    "clippy::unwrap_used",
    "clippy::expect_used",
    "clippy::todo",
    "clippy::unimplemented",
    "clippy::dbg_macro",
];
const SOURCE_EXTS: &[&str] = &["rs", "cpp", "cc", "cxx", "hpp", "h", "inc"];

pub(super) struct HygienePatterns {
    l0_io: Regex,
    rust_macros: Vec<(Regex, &'static str)>,
    allow_attr: Regex,
    inventory: Regex,
    comments: Vec<(Regex, &'static str)>,
    footguns: Vec<(Regex, &'static str)>,
    rust_test_sleep: Regex,
    cpp_extern_c_def: Regex,
}

impl HygienePatterns {
    pub(super) fn compile() -> Result<Self> {
        Ok(Self {
            l0_io: Regex::new(r"\b(?:std|tokio)::(?:fs|net|process)\b")?,
            rust_macros: vec![
                (Regex::new(r"\btodo!\s*\(")?, "todo!() macro"),
                (Regex::new(r"\bunimplemented!\s*\(")?, "unimplemented!() macro"),
                (Regex::new(r"\bdbg!\s*\(")?, "dbg!() macro"),
            ],
            allow_attr: Regex::new(r"#\s*!?\s*\[\s*(?:allow|expect)\s*\(([^)]*)\)\s*\]")?,
            inventory: Regex::new(r"(?m)^[ \t]*//[!/]*[ \t]*@(public-surface|layer)\b")?,
            comments: vec![
                (Regex::new(r"//\s*TODO\b")?, "// TODO placeholder comment"),
                (Regex::new(r"(?i)//\s*mock\b")?, "// mock placeholder comment"),
            ],
            footguns: vec![
                (
                    Regex::new(r#"(?i)\b(?:pkill\s+-f|taskkill\s+/im)\b"#)?,
                    "broad process kill (`pkill -f` / `taskkill /IM`); terminate only tracked child PIDs or Win32 Job Objects",
                ),
            ],
            rust_test_sleep: Regex::new(r"\b(?:std::thread::sleep|thread::sleep|tokio::time::sleep)\s*\(")?,
            cpp_extern_c_def: Regex::new(r#"(?s)\bextern\s+"C"\s+([^{;]+)\{"#)?,
        })
    }
}

pub(super) fn is_test_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let has_test_dir = path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy().to_ascii_lowercase();
        matches!(s.as_str(), "tests" | "benches")
    });
    has_test_dir
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.cpp")
        || name == "tests.rs"
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            if !name.starts_with('.') && !matches!(name.as_str(), "target" | "build") {
                collect_files(&path, out)?;
            }
        } else if ft.is_file() {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase());
            if ext.as_deref().is_some_and(|e| SOURCE_EXTS.contains(&e)) {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn line_at(text: &str, byte_offset: usize) -> usize {
    text[..byte_offset].bytes().filter(|&b| b == b'\n').count() + 1
}

fn collect_cfg_test_mods(files: &[PathBuf]) -> Result<BTreeSet<PathBuf>> {
    let masked_re = Regex::new(
        r"(?s)#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\](?:\s*#\s*\[\s*path\s*=[^\]]*\])?\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;",
    )?;
    let path_re = Regex::new(r#"#\s*\[\s*path\s*=\s*"([^"]+)"\s*\]"#)?;
    let mut result = BTreeSet::new();
    for file in files.iter().filter(|p| p.extension().is_some_and(|e| e == "rs")) {
        let raw = fs::read_to_string(file)?;
        let (masked, _) = scan_lex(&raw, true);
        let Some(parent) = file.parent() else { continue };
        let stem = file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let subdir = (!matches!(stem.as_str(), "lib" | "main" | "mod")).then(|| parent.join(&stem));
        for cap in masked_re.captures_iter(&masked) {
            let Some(whole) = cap.get(0) else { continue };
            let slice = &raw[whole.start()..whole.end()];
            let mut candidates = vec![];
            if let Some(rel) = path_re.captures(slice).and_then(|c| c.get(1)).map(|g| g.as_str()) {
                candidates.push(parent.join(rel));
                if let Some(ref d) = subdir { candidates.push(d.join(rel)); }
            } else {
                let name = &cap[1];
                candidates.push(parent.join(format!("{name}.rs")));
                candidates.push(parent.join(name).join("mod.rs"));
                if let Some(ref d) = subdir {
                    candidates.push(d.join(format!("{name}.rs")));
                    candidates.push(d.join(name).join("mod.rs"));
                }
            }
            for cand in candidates {
                if cand.is_file() { result.insert(cand); }
            }
        }
    }
    Ok(result)
}

fn check_inventory(rel: &str, comments: &str, pats: &HygienePatterns) -> Option<String> {
    pats.inventory.find(comments).map(|m| format!(
        "{rel}:{}: remove the manual header inventory. Use module exports and the architecture graph.",
        line_at(comments, m.start())
    ))
}

pub(super) fn check_production_code(
    rel: &str,
    raw: &str,
    is_rust: bool,
    pats: &HygienePatterns,
) -> Result<Vec<String>> {
    let mut errors = vec![];
    let prod = if is_rust { strip_rust_cfg_test(raw)? } else { raw.to_owned() };
    let (code, comments) = scan_lex(&prod, is_rust);
    if is_rust
        && (rel.starts_with("core/crates/coop-primitives/")
            || rel.starts_with("core/crates/coop-contracts/"))
        && let Some(m) = pats.l0_io.find(&code)
    {
        errors.push(format!("L0 purity violation in `{rel}:{}`: forbidden `{}`", line_at(&code, m.start()), m.as_str()));
    }
    if is_rust {
        for (re, desc) in &pats.rust_macros {
            if let Some(m) = re.find(&code) {
                errors.push(format!("Anti-slop violation in `{rel}:{}`: forbidden {desc}", line_at(&code, m.start())));
            }
        }
        for cap in pats.allow_attr.captures_iter(&code) {
            let compact: String = cap[1].chars().filter(|c| !c.is_whitespace()).collect();
            for lint in FORBIDDEN_ALLOW_LINTS {
                if compact.split(',').any(|item| item == *lint) {
                    let pos = cap.get(0).map_or(0, |m| m.start());
                    errors.push(format!("Lint bypass violation in `{rel}:{}`: forbidden allow/expect({lint})", line_at(&code, pos)));
                }
            }
        }
    }
    errors.extend(check_inventory(rel, &comments, pats));
    for (re, desc) in &pats.comments {
        if let Some(m) = re.find(&comments) {
            errors.push(format!("Source hygiene in `{rel}:{}`: {desc}", line_at(&comments, m.start())));
        }
    }
    if rel != "core/xtask/src/arch_hygiene.rs" {
        for (re, desc) in &pats.footguns {
            if let Some(m) = re.find(&prod) {
                errors.push(format!("Safety violation in `{rel}:{}`: forbidden {desc}", line_at(&prod, m.start())));
            }
        }
    }
    if !is_rust && !rel.ends_with(".h") && !rel.ends_with(".hpp") {
        errors.extend(check_cpp_abi_noexcept(rel, &code, pats));
    }
    Ok(errors)
}

pub(super) fn check_cpp_abi_noexcept(rel: &str, code: &str, pats: &HygienePatterns) -> Vec<String> {
    let mut errors = vec![];
    for cap in pats.cpp_extern_c_def.captures_iter(code) {
        let sig = cap[1].trim();
        if sig.is_empty() || !sig.contains('(') || sig.contains("noexcept") {
            continue;
        }
        let pos = cap.get(0).map_or(0, |m| m.start());
        errors.push(format!(
            "FFI exception firewall violation in `{rel}:{}`: `extern \"C\"` definition missing `noexcept` (mark `noexcept` and guard with `try {{ ... }} catch (...)`)",
            line_at(code, pos)
        ));
    }
    errors
}

pub(super) fn check_rust_test_sleeps(rel: &str, raw: &str, pats: &HygienePatterns) -> Vec<String> {
    let mut errors = vec![];
    let lines: Vec<&str> = raw.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if pats.rust_test_sleep.is_match(line) {
            let prev = idx.checked_sub(1).and_then(|i| lines.get(i)).copied().unwrap_or("");
            if line.contains("// sleep-ok:") || prev.contains("// sleep-ok:") {
                continue;
            }
            errors.push(format!(
                "Non-deterministic test sleep in `{rel}:{}`: use `Notify`/`Barrier`/`tokio::time::pause()` or annotate intentional OS/process lifetime sleeps with `// sleep-ok: <reason>`",
                idx + 1
            ));
        }
    }
    errors
}

pub(super) fn check_ai_doc_hygiene() -> Result<Vec<String>> {
    let retired = Regex::new(r"\b(?:apps/server|apps/desktop|packages/provider-acp|Electron)\b")?;
    let mut targets = vec![root().join("AGENTS.md")];
    let macroscope = root().join(".macroscope");
    if macroscope.is_dir() {
        let mut stack = vec![macroscope];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "md") {
                    targets.push(path);
                }
            }
        }
    }
    targets.sort();
    let mut errors = vec![];
    for path in targets {
        if !path.is_file() {
            continue;
        }
        let rel = path.strip_prefix(root()).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let text = fs::read_to_string(&path)?;
        for (idx, line) in text.lines().enumerate() {
            if let Some(m) = retired.find(line) {
                errors.push(format!(
                    "Retired architecture reference in `{rel}:{}`: `{}` was retired in v0.2.0 (reference `core/bins/coop-server` or `core/bins/coop-desktop` instead)",
                    idx + 1,
                    m.as_str()
                ));
            }
        }
    }
    Ok(errors)
}

pub(super) fn check() -> Result<()> {
    let mut errors = vec![];
    for (layer_idx, names) in LAYERS.iter().enumerate() {
        for &name in *names {
            let rel = if layer_idx == 4 { format!("core/bins/{name}/src/main.rs") } else { format!("core/crates/{name}/src/lib.rs") };
            let path = root().join(&rel);
            if !path.is_file() {
                errors.push(format!("Missing crate entrypoint: {rel}"));
            }
        }
    }
    let mut files = vec![];
    for sub in ["core", "native-cpp", "extensions"] {
        collect_files(&root().join(sub), &mut files)?;
    }
    files.sort();
    let cfg_test_mods = collect_cfg_test_mods(&files)?;
    let pats = HygienePatterns::compile()?;
    for path in &files {
        let rel = path.strip_prefix(root()).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let is_rust = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rs"));
        let raw = fs::read_to_string(path)?;
        if is_rust {
            errors.extend(crate::assertions::check(&rel, &raw)?);
        }
        if is_test_file(path) || cfg_test_mods.contains(path) {
            if raw.contains("@layer") || raw.contains("@public-surface") {
                errors.extend(check_inventory(&rel, &scan_lex(&raw, is_rust).1, &pats));
            }
            if is_rust && rel != "core/xtask/src/tests.rs" {
                errors.extend(check_rust_test_sleeps(&rel, &raw, &pats));
            }
            continue;
        }
        let line_count = raw.lines().count();
        let is_bin_entry = rel.starts_with("core/bins/") && path.file_name().is_some_and(|n| n == "main.rs");
        let max_lines = if is_bin_entry { 500 } else { 600 };
        if line_count > max_lines {
            errors.push(format!("File size violation: `{rel}` has {line_count} lines (limit <= {max_lines})"));
        }
        errors.extend(check_production_code(&rel, &raw, is_rust, &pats)?);
    }
    errors.extend(check_ai_doc_hygiene()?);
    if errors.is_empty() { Ok(()) } else { Err(Error::Check(errors.join("\n"))) }
}
