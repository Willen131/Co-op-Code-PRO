//! Activity survives tail eviction. Only fixed descriptions can cross the hub boundary.
use super::{CommandOutputHub, CommandOutputKey};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};

pub const MAX_ACTIVE_COMMANDS: usize = 256;
const ASSEMBLY_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandWait {
    BuildLock,
}

impl CommandWait {
    // Never echo arbitrary terminal text, including paths, URLs or credentials.
    pub fn detail(self) -> &'static str {
        match self {
            Self::BuildLock => "Waiting for a build or package cache file lock.",
        }
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandActivity {
    pub last_output_ms: Option<u64>,
    pub waiting: Option<CommandWait>,
}

impl CommandOutputHub {
    /// Query only the commands known to be active in the caller's run.
    pub fn activity(&self, thread: &str, items: &HashSet<String>) -> CommandActivity {
        let mut result = CommandActivity::default();
        if items.is_empty() {
            return result;
        }
        let state = self.state.lock();
        for (key, entry) in &state.activity.entries {
            if key.thread_id == thread && items.contains(&key.item_id) {
                result.last_output_ms = result.last_output_ms.max(entry.activity.last_output_ms);
                result.waiting = result.waiting.or(entry.activity.waiting);
            }
        }
        result
    }
}

#[derive(Default)]
pub(super) struct ActivityLog {
    entries: HashMap<CommandOutputKey, Entry>,
    sequence: u64,
}

impl ActivityLog {
    pub(super) fn contains(&self, key: &CommandOutputKey) -> bool {
        self.entries.contains_key(key)
    }

    pub(super) fn remove(&mut self, key: &CommandOutputKey) {
        self.entries.remove(key);
    }

    pub(super) fn remove_thread(&mut self, thread: &str) {
        self.entries.retain(|key, _| key.thread_id != thread);
    }

    pub(super) fn observe(&mut self, key: &CommandOutputKey, text: &str, cumulative: bool) {
        if self.entries.len() == MAX_ACTIVE_COMMANDS
            && !self.contains(key)
            && let Some(old) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.sequence)
                .map(|(key, _)| key.clone())
        {
            self.remove(&old);
        }
        self.sequence += 1;
        let entry = self.entries.entry(key.clone()).or_default();
        entry.sequence = self.sequence;
        let delta = if cumulative { entry.suffix(text) } else { text };
        if delta.is_empty() {
            return;
        }
        entry.digest.write(delta.as_bytes());
        entry.length += delta.len();
        if let Some(waiting) = entry.line.update(delta) {
            entry.activity.last_output_ms = Some(coop_sys_telemetry::unix_time_ms());
            entry.activity.waiting = waiting;
        }
    }
}

#[derive(Default)]
struct Entry {
    sequence: u64,
    activity: CommandActivity,
    length: usize,
    digest: DefaultHasher,
    line: Line,
}

impl Entry {
    // After tail eviction or truncation, duplicate cumulative snapshots are still
    // quiet. Detect rewrites without keeping a second copy of the output.
    fn suffix<'a>(&mut self, text: &'a str) -> &'a str {
        if let Some(prefix) = text.get(..self.length) {
            let mut digest = DefaultHasher::new();
            digest.write(prefix.as_bytes());
            if self.digest.finish() == digest.finish() {
                return &text[self.length..];
            }
        }
        self.digest = DefaultHasher::new();
        self.length = 0;
        self.line = Line::default();
        text
    }
}

#[derive(Default)]
enum Escape {
    #[default]
    Text,
    Esc,
    Csi,
    String,
    StringEsc,
}

#[derive(Default)]
struct Line {
    escape: Escape,
    text: String,
    matched: Option<CommandWait>,
}

impl Line {
    // Outer None means no visible activity. Some(None) means ordinary progress.
    fn update(&mut self, delta: &str) -> Option<Option<CommandWait>> {
        use Escape::*;
        let mut visible = false;
        let mut latest = None;
        for ch in delta.chars() {
            self.escape = match (&self.escape, ch) {
                (String | StringEsc, '\x07' | '\u{9c}') | (StringEsc, '\\') => Text,
                (String | StringEsc, '\x1b') => StringEsc,
                (String | StringEsc, _) => String,
                (_, '\x1b') => Esc,
                (Esc, '[') | (_, '\u{9b}') => Csi,
                (Esc, ']' | 'P' | 'X' | '^' | '_') | (_, '\u{9d}') => String,
                (Esc, ' '..='/') => Esc,
                (Esc, _) | (Csi, '@'..='~') => Text,
                (Csi, _) => Csi,
                (Text, '\r' | '\n') => {
                    if visible {
                        latest = Some(self.classify());
                        visible = false;
                    }
                    self.text.clear();
                    self.matched = None;
                    Text
                }
                (Text, ch) => {
                    if ch.is_whitespace() {
                        if !self.text.is_empty() && !self.text.ends_with(' ') {
                            self.push(' ');
                        }
                    } else if !ch.is_control() {
                        visible = true;
                        self.push(ch.to_ascii_lowercase());
                    }
                    Text
                }
            };
        }
        if visible {
            Some(self.classify())
        } else {
            latest
        }
    }

    fn push(&mut self, ch: char) {
        if self.text.len() + ch.len_utf8() > ASSEMBLY_BYTES {
            self.matched = self.classify();
            self.text
                .drain(..self.text.floor_char_boundary(ASSEMBLY_BYTES / 2));
        }
        self.text.push(ch);
    }

    fn classify(&self) -> Option<CommandWait> {
        self.matched.or_else(|| {
            let line = self.text.as_str();
            (line.contains("waiting for file lock")
                || line.contains("waiting for a file lock")
                || line.contains("waiting for build lock")
                || line.contains("waiting for the build lock")
                || line.contains(".cargo-lock")
                || (line.contains("waiting for lock")
                    && (line.contains("build")
                        || line.contains("cargo")
                        || line.contains("package cache"))))
            .then_some(CommandWait::BuildLock)
        })
    }
}
