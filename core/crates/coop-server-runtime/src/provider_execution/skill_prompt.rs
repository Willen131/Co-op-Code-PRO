//! Only resolve visible invocations in the current message. Paths never come
//! from composer records, previous turns, attachments, or provider output.
use crate::skill_roots::{self, Collection};
use std::{
    borrow::Cow,
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

struct Mention<'a> {
    start: usize,
    end: usize,
    name: &'a str,
}

pub(in crate::provider_execution) fn valid_name(name: &str) -> bool {
    name.len() <= 128
        && name.split(':').all(|part| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
        && name.bytes().any(|c| c.is_ascii_alphabetic())
}

fn reserved(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "agents"
            | "bug"
            | "clear"
            | "color"
            | "compact"
            | "config"
            | "context"
            | "cost"
            | "debug"
            | "doctor"
            | "exit"
            | "export"
            | "fast"
            | "feedback"
            | "fork"
            | "help"
            | "hooks"
            | "ide"
            | "init"
            | "install"
            | "login"
            | "logout"
            | "mcp"
            | "memory"
            | "model"
            | "output-style"
            | "permissions"
            | "plan"
            | "plugin"
            | "privacy-settings"
            | "quit"
            | "reload-plugins"
            | "rename"
            | "reset"
            | "resume"
            | "review"
            | "rewind"
            | "sandbox"
            | "security-review"
            | "settings"
            | "skills"
            | "stats"
            | "status"
            | "tasks"
            | "terminal-setup"
            | "theme"
            | "usage"
            | "vim"
    )
}

fn mentions(text: &str) -> Vec<Mention<'_>> {
    let mut out = Vec::new();
    let mut offset = 0;
    let mut fence: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let mut pos = offset;
        offset += line.len();
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        fence = ["~~~", "```"].into_iter().find(|s| trimmed.starts_with(*s));
        if fence.is_some() || trimmed.starts_with('>') {
            continue;
        }
        let mut inline = false;
        for token in line.split_inclusive(char::is_whitespace) {
            let at = pos;
            pos += token.len();
            if token.contains('`') {
                inline ^= token.matches('`').count() % 2 == 1;
                continue;
            }
            if inline {
                continue;
            }
            let word = token
                .trim_end()
                .trim_end_matches([',', '.', '!', '?', '，', '。']);
            let label = word
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.split_once("](coop-context://v1/skill/"))
                .filter(|(_, id)| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                })
                .map_or(word, |(label, _)| label);
            let name = if let Some(name) = label.strip_prefix('$') {
                name
            } else if at == 0
                && let Some(command) = label.strip_prefix('/')
            {
                if reserved(command) {
                    return Vec::new();
                }
                command.strip_prefix("skill:").unwrap_or(command)
            } else {
                continue;
            };
            if valid_name(name) {
                out.push(Mention {
                    start: at,
                    end: at + word.len(),
                    name,
                });
                if out.len() > 32 {
                    return Vec::new();
                }
            }
        }
    }
    out
}

// Match the bounded front matter read used by provider skill discovery.
// A directory name must not bypass an explicitly hidden or renamed skill.
fn visible(path: &Path, folder: &str) -> Option<bool> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(8192)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next()? != "---" {
        return Some(true);
    }
    for line in lines {
        if line == "---" {
            return Some(true);
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['\'', '"']).trim();
        match key.trim_end() {
            "user-invocable" if value.eq_ignore_ascii_case("false") => return Some(false),
            "name" if !value.is_empty() && value != folder => return Some(false),
            _ => {}
        }
    }
    None
}

fn document(root: &Collection, name: &str) -> Option<PathBuf> {
    let (namespace, folder) = name
        .rsplit_once(':')
        .map_or((None, name), |(ns, f)| (Some(ns), f));
    if namespace != root.namespace.as_deref() || folder.eq_ignore_ascii_case("node_modules") {
        return None;
    }
    let dir = root.path.join(folder);
    if !skill_roots::plain_directory(&dir) {
        return None;
    }
    let path = dir.join("SKILL.md");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file()
        || meta.is_symlink()
        || meta.len() == 0
        || !matches!(fs::symlink_metadata(dir.join("SKILL.md.coop-disabled")), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let raw = path.to_str()?;
    if raw.len() > 4096 || raw.contains(char::is_control) || !visible(&path, folder)? {
        return None;
    }
    Some(path)
}

fn instruction(path: &Path) -> String {
    let escaped = path
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('[', "&#91;")
        .replace(']', "&#93;")
        .replace('`', "&#96;");
    format!("[The user invoked this skill. Follow the instructions at: {escaped}]")
}

fn claude_command_conflict(roots: &[Collection], name: &str) -> bool {
    if reserved(name) {
        return true;
    }
    let (namespace, folder) = name
        .rsplit_once(':')
        .map_or((None, name), |(ns, f)| (Some(ns), f));
    roots
        .iter()
        .filter(|root| root.namespace.as_deref() == namespace)
        .any(|root| {
            let Some(base) = root.path.parent() else {
                return true;
            };
            let commands = base.join("commands");
            match fs::symlink_metadata(&commands) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                _ => {
                    !skill_roots::plain_directory(&commands)
                        || !matches!(fs::symlink_metadata(commands.join(format!("{folder}.md"))),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                }
            }
        })
}

fn route<'a>(
    text: &'a str,
    driver: &str,
    tokens: &[Mention<'_>],
    roots: &[Collection],
) -> Cow<'a, str> {
    let mut paths = HashMap::new();
    let mut out = String::new();
    let mut cursor = 0;
    for token in tokens {
        let name = token.name;
        let Some(path) = paths.entry(name).or_insert_with(|| {
            let mut found = roots.iter().filter_map(|root| document(root, name));
            let path = found.next()?;
            found.next().is_none().then_some(path)
        }) else {
            continue;
        };
        let leading = tokens.len() == 1
            && token.start == 0
            && text[token.end..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
        let replacement = match driver {
            "codex" => format!("${name}"),
            "claudeAgent" if leading && !claude_command_conflict(roots, name) => format!("/{name}"),
            "pi" if leading => format!("/skill:{name}"),
            _ => instruction(path),
        };
        out.push_str(&text[cursor..token.start]);
        out.push_str(&replacement);
        cursor = token.end;
    }
    if cursor == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[cursor..]);
    Cow::Owned(out)
}

pub(super) fn project<'a>(
    text: &'a str,
    driver: &str,
    roots: impl FnOnce() -> Vec<Collection>,
) -> Cow<'a, str> {
    if !text.contains('$') && !text.starts_with(['/', '[']) {
        return Cow::Borrowed(text);
    }
    let tokens = mentions(text);
    if tokens.is_empty() {
        return Cow::Borrowed(text);
    }
    route(text, driver, &tokens, &roots())
}

#[cfg(test)]
#[path = "admit/skill_prompt_tests.rs"]
mod tests;
