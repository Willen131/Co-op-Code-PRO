//! @layer L2
//! @purpose High-risk path and command redline scanner for delegated subagent approval requests
//! @invariants Zero panics; blocks sensitive dirs, workspace escapes, privilege/network/delete commands
//! @public-surface scan_high_risk_redlines

use std::sync::OnceLock;

use regex::Regex;

use crate::approval_engine::ApprovalRequestKind;

fn is_sensitive_path(value: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    let slashed = value.replace('\\', "/");
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|/)(?:\.git|\.env[^/]*|\.coop-code|appdata|\.codex|\.claude|\.gemini|\.ssh|\.aws)(?:/|$)").ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(&slashed))
}

fn is_win_root(root: &str) -> bool {
    let b = root.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

fn lexical_resolve(root: &str, raw: &str, win: bool) -> Option<(String, String)> {
    let norm_root = root.replace('\\', "/");
    let norm_raw = raw.replace('\\', "/");
    let combined = if (win && is_win_root(&norm_raw)) || (!win && norm_raw.starts_with('/')) {
        norm_raw
    } else {
        format!("{}/{}", norm_root.trim_end_matches('/'), norm_raw)
    };
    let (prefix, rest) = if win {
        if combined.len() < 3 || !is_win_root(&combined) {
            return None;
        }
        (combined[..3].to_ascii_lowercase(), &combined[3..])
    } else {
        if !combined.starts_with('/') {
            return None;
        }
        (String::from("/"), &combined[1..])
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            stack.pop();
        } else {
            stack.push(seg);
        }
    }
    let resolved = format!("{prefix}{}", stack.join("/"));
    let cmp_root = if win {
        let mut r_stack = Vec::new();
        let r_prefix = norm_root[..3].to_ascii_lowercase();
        for seg in norm_root[3..].split('/') {
            if !seg.is_empty() && seg != "." {
                if seg == ".." { r_stack.pop(); } else { r_stack.push(seg); }
            }
        }
        format!("{r_prefix}{}", r_stack.join("/"))
    } else {
        let mut r_stack = Vec::new();
        for seg in norm_root[1..].split('/') {
            if !seg.is_empty() && seg != "." {
                if seg == ".." { r_stack.pop(); } else { r_stack.push(seg); }
            }
        }
        format!("/{}", r_stack.join("/"))
    };
    Some((cmp_root, resolved))
}

fn path_risk(root: &str, raw: &str, allow_root: bool) -> Option<&'static str> {
    static BAD_CHARS: OnceLock<Option<Regex>> = OnceLock::new();
    let win = is_win_root(root);
    let posix = root.starts_with('/');
    let target = raw.replace('\\', "/");
    let has_bad = BAD_CHARS
        .get_or_init(|| Regex::new(r#"[~$%*?"'<>|{}\[\]\x00-\x1f]"#).ok())
        .as_ref()
        .is_some_and(|re| re.is_match(&target));
    let tail_after_drive = if target.len() >= 3 && is_win_root(&target) {
        &target[3..]
    } else {
        target.as_str()
    };
    let bad_trailing = target
        .split('/')
        .any(|p| p != ".." && p != "." && (p.ends_with(' ') || p.ends_with('.')));
    if (!win && !posix)
        || target.is_empty()
        || target.starts_with("//")
        || has_bad
        || (win && target.starts_with('/'))
        || (!win && target.contains(':'))
        || tail_after_drive.contains(':')
        || bad_trailing
    {
        return Some("Ambiguous or unbounded path");
    }
    let (norm_root, resolved) = lexical_resolve(root, &target, win)?;
    let cmp_root = if win { norm_root.to_ascii_lowercase() } else { norm_root.clone() };
    let cmp_res = if win { resolved.to_ascii_lowercase() } else { resolved.clone() };
    let inside = if cmp_res == cmp_root {
        allow_root
    } else {
        let prefix = if cmp_root.ends_with('/') {
            cmp_root
        } else {
            format!("{cmp_root}/")
        };
        cmp_res.starts_with(&prefix)
    };
    if !inside {
        return Some("Project root or outside workspace");
    }
    if is_sensitive_path(&resolved) || is_sensitive_path(&target) {
        return Some("Sensitive configuration path");
    }
    None
}

fn command_risk(command: &str, root: &str) -> Option<&'static str> {
    static ELEV_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static NET_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static EXEC_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static GIT_DESTR_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static DEL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static SIMPLE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static ONE_PATH_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let text = command.trim();
    if ELEV_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:sudo|runas|icacls|chown|chmod|set-itemproperty|reg(?:\.exe)?\s+(?:add|delete))\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
    {
        return Some("Elevated or system modification");
    }
    if NET_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:curl|wget|invoke-webrequest|invoke-restmethod|iwr|irm)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
    {
        return Some("Potential credential transfer");
    }
    if EXEC_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:pwsh|powershell|eval|iex|invoke-expression|base64)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
    {
        return Some("Encoded or indirect execution");
    }
    if GIT_DESTR_RE
        .get_or_init(|| Regex::new(r"(?i)\bgit\b.*\b(?:push|reset|clean)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
    {
        return Some("Potentially destructive git operation");
    }
    if DEL_RE
        .get_or_init(|| Regex::new(r"(?i)^(?:rm|remove-item|del|rd|rmdir)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
    {
        return Some("Potentially destructive deletion");
    }
    if SIMPLE_RE
        .get_or_init(|| Regex::new(r"^(?:git (?:status|diff|log|branch|show)(?: (?:--short|--stat|--name-only|--oneline|-s))?|(?:npm|pnpm|vp|yarn) (?:run )?(?:test|lint|typecheck)|pwd|ls|dir)$").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
    {
        return None;
    }
    if let Some(arg) = ONE_PATH_RE
        .get_or_init(|| Regex::new(r"^(?:cat|ls|mkdir|touch|git add|git diff|git status) ([a-zA-Z0-9_./:\\-]+)$").ok())
        .as_ref()
        .and_then(|re| re.captures(text))
        .and_then(|cap| cap.get(1))
        .map(|m| m.as_str())
        && !arg.starts_with('-')
    {
        return path_risk(root, arg, false);
    }
    Some("Unrecognized command or shell syntax")
}

pub fn scan_high_risk_redlines(
    root: &str,
    kind: ApprovalRequestKind,
    prompt: Option<&str>,
    reason: Option<&str>,
    detail: Option<&str>,
) -> Option<&'static str> {
    static GRANT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static TOOL_PREFIX_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CWD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static EXTRA_RISK_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static FILE_LINE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static CMD_CWD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static SPLIT_CMD_RE: OnceLock<Option<Regex>> = OnceLock::new();

    let Some(prompt_trimmed) = prompt.map(str::trim).filter(|s| !s.is_empty()) else {
        return Some("Missing approval target or workspace");
    };
    if !root.starts_with('/') && !is_win_root(root) {
        return Some("Missing approval target or workspace");
    }
    let grant_re = GRANT_RE.get_or_init(|| Regex::new(r"(?i)\b(?:grantRoot|network)\s*=").ok());
    let prefix_re = TOOL_PREFIX_RE.get_or_init(|| Regex::new(r#"(?i)(?:^|[\s"'(,;=])([a-z_][\w.-]+)\s*:"#).ok());
    for field in [Some(prompt_trimmed), reason, detail].into_iter().flatten() {
        if grant_re.as_ref().is_some_and(|re| re.is_match(field)) {
            return Some("Protected permissions or tool request");
        }
        if let Some(re) = prefix_re.as_ref() {
            for cap in re.captures_iter(field) {
                if cap.get(1).is_some_and(|m| !m.as_str().eq_ignore_ascii_case("bash")) {
                    return Some("Protected permissions or tool request");
                }
            }
        }
    }
    let cwd_re = CWD_RE.get_or_init(|| Regex::new(r"(?i)\bcwd\s*=").ok());
    let extra_re = EXTRA_RISK_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:git\s+(?:push|reset|clean)|sudo|runas|reg|rm|del|rd|rmdir|remove-item|set-itemproperty|chmod|icacls|chown|curl|wget|iwr|irm|invoke-\w+|pwsh|powershell|iex|eval|base64)\b|\.\.[\\/]|&&|[<>|;$`]").ok()
    });
    for extra in [reason, detail].into_iter().flatten() {
        if cwd_re.as_ref().is_some_and(|re| re.is_match(extra))
            || extra_re.as_ref().is_some_and(|re| re.is_match(extra))
            || extra.split(|c: char| c.is_whitespace() || "\"'=(),;".contains(c)).any(|tok| {
                is_sensitive_path(tok)
                    || ((tok.starts_with('/') || tok.starts_with('\\') || tok.starts_with('~') || is_win_root(tok))
                        && path_risk(root, tok, false).is_some())
            })
        {
            return Some("Suspicious approval details");
        }
    }
    match kind {
        ApprovalRequestKind::FileChange => {
            if cwd_re.as_ref().is_some_and(|re| re.is_match(prompt_trimmed)) {
                return Some("Unexpected working directory");
            }
            let line_re = FILE_LINE_RE.get_or_init(|| Regex::new(r"(?i)^(?:add|update|delete) (.+)$").ok());
            for line in prompt_trimmed.lines() {
                let body = line_re
                    .as_ref()
                    .and_then(|re| re.captures(line))
                    .and_then(|c| c.get(1))
                    .map_or(line, |m| m.as_str());
                for target in body.split(" -> ") {
                    if target.chars().any(|c| c.is_whitespace() || ";`&".contains(c))
                        || (target.contains('+') && target.contains(" more"))
                    {
                        return Some("Unrecognized file change");
                    }
                    if let Some(risk) = path_risk(root, target, false) {
                        return Some(risk);
                    }
                }
            }
            None
        }
        ApprovalRequestKind::Command => {
            let mut command = prompt_trimmed;
            if let Some(cap) = CMD_CWD_RE
                .get_or_init(|| Regex::new(r"(?i)\r?\ncwd=((?:[a-z]:[\\/]|/)[a-zA-Z0-9_.\\/-]*)$").ok())
                .as_ref()
                .and_then(|re| re.captures(prompt_trimmed))
            {
                if let Some(dir) = cap.get(1)
                    && path_risk(root, dir.as_str(), true).is_some()
                {
                    return Some("Untrusted working directory");
                }
                if let Some(m) = cap.get(0) {
                    command = &prompt_trimmed[..m.start()];
                }
            }
            let splitter = SPLIT_CMD_RE.get_or_init(|| Regex::new(r"&&|\|\|?|;|\r?\n|\$\(|\)|`").ok());
            if let Some(re) = splitter.as_ref() {
                for part in re.split(command) {
                    if let Some(risk) = command_risk(part, root) {
                        return Some(risk);
                    }
                }
            }
            if prompt_trimmed.chars().any(|c| "$()`".contains(c)) {
                return Some("Shell substitution");
            }
            None
        }
        _ => Some("Unsupported approval kind"),
    }
}
