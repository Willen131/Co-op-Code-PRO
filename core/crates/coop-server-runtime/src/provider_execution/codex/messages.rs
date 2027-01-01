//! Turn-local positions preserve first-seen message order across interleaved Codex updates.
use super::{MAX_OUTPUT, Result};
use serde_json::Value;
use std::{collections::HashMap, time::Instant};

pub(super) const MAX_ITEMS: usize = 1024;

// Astra mirrors the structured questions as a plain-text list. Only remove an exact
// match at a paragraph boundary, retaining any other assistant text verbatim.
pub(super) fn without_question_list<'a>(text: &'a str, questions: &[Value]) -> Option<&'a str> {
    let mut body = text.trim_end();
    for (index, question) in questions.iter().enumerate().rev() {
        if let Some(options) = question["options"].as_array() {
            for option in options.iter().rev() {
                let label = option.as_str().or_else(|| option["label"].as_str())?;
                body = body.strip_suffix(label)?.strip_suffix("\n- ")?;
            }
        }
        body = body.strip_suffix(question["title"].as_str()?)?;
        if index > 0 || !body.is_empty() {
            body = body.strip_suffix("\n\n")?;
        }
    }
    Some(body)
}

#[derive(Default)]
pub(super) struct MessageIndex {
    // A completed ID remains in the table with no writable position.
    positions: HashMap<String, Option<usize>>,
    delta_bytes: usize,
    completed_bytes: usize,
    last_flush: Option<Instant>,
}

impl MessageIndex {
    pub(super) fn accepts(&self, id: &str) -> bool {
        !matches!(self.positions.get(id), Some(None))
    }
    fn insert(
        &mut self,
        messages: &mut Vec<(String, String)>,
        id: &str,
        completed: Option<&str>,
    ) -> Result<usize> {
        let position = messages.len();
        if self.positions.len() >= MAX_ITEMS {
            return Err("too many Codex items".into());
        }
        messages.push((id.into(), completed.unwrap_or_default().into()));
        self.positions
            .insert(id.into(), completed.is_none().then_some(position));
        Ok(position)
    }

    /// Return a position only when a new partial snapshot should be persisted.
    pub(super) fn delta(
        &mut self,
        messages: &mut Vec<(String, String)>,
        id: &str,
        delta: &str,
    ) -> Result<Option<usize>> {
        if delta.is_empty() {
            return Ok(None);
        }
        let position = match self.positions.get(id) {
            Some(None) => return Ok(None),
            Some(Some(index)) => Some(*index),
            None => None,
        };
        self.delta_bytes = self
            .delta_bytes
            .saturating_add(delta.len())
            .saturating_add(id.len());
        if self.delta_bytes > MAX_OUTPUT {
            return Err("Codex stream limit exceeded".into());
        }
        let index = match position {
            Some(index) => index,
            None => self.insert(messages, id, None)?,
        };
        let text = &mut messages.get_mut(index).ok_or("missing Codex message")?.1;
        let before = text.len();
        text.push_str(delta);
        // Geometric snapshots bound repeated writes for token-at-a-time responses.
        let snapshot =
            before == 0 || (before / 128).checked_ilog2() != (text.len() / 128).checked_ilog2();
        // A slow stream may stay below the next geometric checkpoint for minutes.
        let overdue = self
            .last_flush
            .is_some_and(|last| last.elapsed() >= super::FLUSH_INTERVAL);
        Ok((snapshot || overdue).then_some(index))
    }

    pub(super) fn mark_published(&mut self) {
        self.last_flush = Some(Instant::now());
    }

    pub(super) fn complete(
        &mut self,
        messages: &mut Vec<(String, String)>,
        id: &str,
        text: &str,
    ) -> Result<Option<usize>> {
        self.completed_bytes = self
            .completed_bytes
            .saturating_add(text.len())
            .saturating_add(id.len());
        if self.completed_bytes > MAX_OUTPUT {
            return Err("Codex output limit exceeded".into());
        }
        if let Some(position) = self.positions.get_mut(id) {
            let Some(index) = position.take() else {
                return Ok(None);
            };
            // Some servers send only a completion marker after the text deltas.
            if !text.trim().is_empty() {
                text.clone_into(&mut messages.get_mut(index).ok_or("missing Codex message")?.1);
            }
            Ok(Some(index))
        } else if text.trim().is_empty() {
            if self.positions.len() >= MAX_ITEMS {
                return Err("too many Codex items".into());
            }
            self.positions.insert(id.to_owned(), None);
            Ok(None)
        } else {
            self.insert(messages, id, Some(text)).map(Some)
        }
    }
}
