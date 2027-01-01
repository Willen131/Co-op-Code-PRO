use crate::provider_execution::programs::{
    Program, ProgramMeta, antigravity_profile, default_antigravity_profile,
};
use coop_sandbox::ManagedSkills;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn home_key(driver: &str) -> &'static str {
    match driver {
        "claudeAgent" => "CLAUDE_CONFIG_DIR",
        "codex" => "CODEX_HOME",
        "pi" => "PI_CODING_AGENT_DIR",
        "opencode" => "OPENCODE_CONFIG_DIR",
        "antigravity" => "ANTIGRAVITY_PROFILE_DIR",
        "cursor" => "CURSOR_CONFIG_DIR",
        "muse" => "MUSE_HOME",
        "kiro" => "KIRO_HOME",
        "fx" => "FX_HOME",
        "grok" => "GROK_HOME",
        _ => "HOME",
    }
}

// Programs supplied directly by the host may not have a metadata record.
pub(crate) fn program_home(program: &Program, meta: Option<&ProgramMeta>) -> Option<PathBuf> {
    meta.and_then(|m| m.home_path.clone()).or_else(|| {
        let key = home_key(program.driver);
        program
            .environment
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, path)| PathBuf::from(path))
    })
}

fn expand(raw: &str, user: Option<&Path>) -> Option<PathBuf> {
    let raw = raw.trim();
    #[cfg(windows)]
    let raw = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let path = match raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        Some(rel) => user?.join(rel),
        None => PathBuf::from(raw),
    };
    super::local(&path).then_some(path)
}

pub struct InstanceProfile {
    pub home: Option<PathBuf>,
    pub managed: Option<ManagedSkills>,
}

/// Discovery and execution share the same precedence. A managed Codex login
/// belongs to its shadow. An explicit profile opts out of host skill mirroring.
pub fn instance_profile(
    driver: &str,
    id: &str,
    entry: &Value,
    home: Option<&Path>,
    user: Option<&Path>,
    codex_shadow: Option<&Path>,
    managed_antigravity: bool,
) -> Option<InstanceProfile> {
    let config = &entry["config"];
    let explicit = match &config["homePath"] {
        Value::Null => None,
        Value::String(s) if s.trim().is_empty() => None,
        Value::String(s) => Some(expand(s, user)?),
        _ => return None,
    };
    if let Some(shadow) = codex_shadow {
        return Some(InstanceProfile {
            home: Some(shadow.to_owned()),
            managed: explicit.is_none().then_some(ManagedSkills::Codex),
        });
    }
    if explicit.is_none() && managed_antigravity {
        let home = home?;
        return Some(InstanceProfile {
            home: Some(
                antigravity_profile(home, id, config)
                    .unwrap_or_else(|| default_antigravity_profile(home, id)),
            ),
            managed: Some(ManagedSkills::Antigravity),
        });
    }
    let key = home_key(driver);
    let environment = entry["environment"].as_array().and_then(|vars| {
        vars.iter().rev().find(|v| {
            v["name"]
                .as_str()
                .is_some_and(|k| k.eq_ignore_ascii_case(key))
        })
    });
    let path = if explicit.is_some() {
        explicit
    } else if let Some(var) = environment {
        // Never expose secret values as filesystem paths in prompts or listings.
        if var["valueRedacted"] == true || var["sensitive"] == true || !var["secret"].is_null() {
            return None;
        }
        Some(expand(var["value"].as_str()?, user)?)
    } else if driver == "antigravity" {
        home.and_then(|dir| antigravity_profile(dir, id, config))
    } else {
        None
    };
    Some(InstanceProfile {
        home: path,
        managed: None,
    })
}
