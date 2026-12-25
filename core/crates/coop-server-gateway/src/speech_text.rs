//! Apply the caller's dictionary and remove fillers only from completed text.
use super::{GatewayError, bad};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;

pub(super) struct Rules {
    dictionary: HashMap<String, String>,
    aliases: Option<Regex>,
    fillers: Option<Regex>,
}

fn word(c: char) -> bool {
    // Adjacent Han and kana characters are valid boundaries for a Latin term.
    (c.is_alphanumeric() || c == '_')
        && !matches!(c as u32,0x3040..=0x30ff|0x3400..=0x9fff|0x20000..=0x323af)
}
fn whole(text: &str, range: std::ops::Range<usize>) -> bool {
    !text[..range.start].chars().next_back().is_some_and(word)
        && !text[range.end..].chars().next().is_some_and(word)
}

impl Rules {
    pub(super) fn new(options: &Value, english_model: bool) -> Result<Self, GatewayError> {
        let compile =
            |pattern: &str| Regex::new(pattern).map_err(|_| bad("Invalid speech text rules."));
        let mut dictionary = HashMap::new();
        for entry in options["speechCustomWords"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let term = entry["term"]
                .as_str()
                .ok_or_else(|| bad("Invalid custom word."))?
                .trim();
            for spelling in std::iter::once(term).chain(
                entry["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            ) {
                let normalized = spelling
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                if !normalized.is_empty() {
                    dictionary
                        .entry(normalized)
                        .or_insert_with(|| term.to_owned());
                }
            }
        }
        let aliases = if dictionary.is_empty() {
            None
        } else {
            let mut spellings = dictionary.keys().collect::<Vec<_>>();
            spellings.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
            let joined = spellings
                .into_iter()
                .map(|s| regex::escape(s))
                .collect::<Vec<_>>()
                .join("|");
            Some(compile(&format!("(?i:{joined})"))?)
        };
        let fillers = if options["speechRemoveFillerWords"] == true {
            let base = options["speechLanguage"]
                .as_str()
                .unwrap_or_default()
                .split(['-', '_'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let extra = match base.as_str() {
                _ if english_model => "|um|ah|eh",
                "en" => "|um|ah|eh",
                "de" => "|ähm|äh",
                "fr" => "|euh",
                _ => "",
            };
            let cue = options["speechCorrectionWord"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(r"\s+");
            let stem = if cue.is_empty() {
                String::new()
            } else {
                format!("(?P<cue>{cue})|")
            };
            Some(compile(&format!(
                "(?i:{stem}(?:uhhh|uhh|uhm|uh|umm|ehh|ehm|ahm|hmm|hm|mmm|хм|ммм{extra}))"
            ))?)
        } else {
            None
        };
        Ok(Self {
            dictionary,
            aliases,
            fillers,
        })
    }

    pub(super) fn apply(&self, text: &str, complete: bool) -> String {
        let corrected = if let Some(re) = &self.aliases {
            let mut out = String::new();
            let mut start = 0;
            for m in re.find_iter(text) {
                if whole(text, m.range())
                    && let Some(term) = self.dictionary.get(&m.as_str().to_lowercase())
                {
                    out.push_str(&text[start..m.start()]);
                    out.push_str(term);
                    start = m.end();
                }
            }
            out.push_str(&text[start..]);
            std::borrow::Cow::Owned(out)
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        let Some(re) = self.fillers.as_ref().filter(|_| complete) else {
            return corrected.trim().to_owned();
        };
        let mut out = String::new();
        let mut start = 0;
        for captures in re.captures_iter(&corrected) {
            let Some(m) = captures.get(0) else {
                continue;
            };
            if captures.name("cue").is_some() || !whole(&corrected, m.range()) {
                continue;
            }
            out.push_str(&corrected[start..m.start()]);
            start = m.end();
            if corrected[start..].starts_with([',', '.']) {
                start += 1;
            }
        }
        out.push_str(&corrected[start..]);
        out.lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_owned()
    }
}
