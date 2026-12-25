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

const REQUIRED_HEADER_TAGS: &[&str] = &["@layer", "@purpose", "@invariants", "@public-surface"];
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
    comments: Vec<(Regex, &'static str)>,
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
            comments: vec![
                (Regex::new(r"//\s*TODO\b")?, "// TODO placeholder comment"),
                (Regex::new(r"(?i)//\s*mock\b")?, "// mock placeholder comment"),
            ],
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
    for (re, desc) in &pats.comments {
        if let Some(m) = re.find(&comments) {
            errors.push(format!("Anti-slop violation in `{rel}:{}`: forbidden {desc}", line_at(&comments, m.start())));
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
                continue;
            }
            let head: String = fs::read_to_string(&path)?.lines().take(16).collect::<Vec<_>>().join("\n");
            for tag in REQUIRED_HEADER_TAGS {
                if !head.contains(tag) {
                    errors.push(format!("{rel}: missing required header tag `{tag}` in top 16 lines"));
                }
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
        if is_test_file(path) || cfg_test_mods.contains(path) { continue; }
        let rel = path.strip_prefix(root()).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let raw = fs::read_to_string(path)?;
        let line_count = raw.lines().count();
        let is_bin_entry = rel.starts_with("core/bins/") && path.file_name().is_some_and(|n| n == "main.rs");
        let max_lines = if is_bin_entry { 500 } else { 600 };
        if line_count > max_lines {
            errors.push(format!("File size violation: `{rel}` has {line_count} lines (limit <= {max_lines})"));
        }
        let is_rust = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("rs"));
        errors.extend(check_production_code(&rel, &raw, is_rust, &pats)?);
    }
    if errors.is_empty() { Ok(()) } else { Err(Error::Check(errors.join("\n"))) }
}
