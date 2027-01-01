use super::*;
use crate::tiered_gateway::{CompactToolSpec, McpTieredGateway};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BytePage {
    pub ref_id: String,
    pub text: String,
    pub byte_offset: usize,
    pub next_byte_offset: Option<usize>,
    pub total_bytes: usize,
    pub has_more: bool,
    pub clamped: bool,
}

impl OutputDietStore {
    pub fn expand_bytes(
        &self,
        ref_id: &str,
        caller: &ExpandCallerScope,
        offset: usize,
        max_bytes: usize,
        parent_of: impl FnMut(&ThreadId) -> Option<ThreadId>,
    ) -> Result<BytePage, ContextDietError> {
        let (owner, text, clamped) = self.authorized_snapshot(ref_id, caller, parent_of)?;
        let end = text.floor_char_boundary(offset.saturating_add(max_bytes.min(32_000)));
        if !text.is_char_boundary(offset) || (end == offset && offset < text.len()) {
            return Err(ContextDietError::InvalidRequest {
                message: "Invalid UTF-8 offset or page too small for next character".into(),
            });
        }
        let has_more = end < text.len();
        let ref_id = ref_id.trim().trim_start_matches('#');
        self.record_read(&owner, ref_id, &text);
        Ok(BytePage {
            ref_id: ref_id.to_owned(),
            text: text[offset..end].to_owned(),
            byte_offset: offset,
            next_byte_offset: has_more.then_some(end),
            total_bytes: text.len(),
            has_more,
            clamped,
        })
    }

    pub fn compact_signature(name: &str, description: &str, schema: serde_json::Value) -> String {
        McpTieredGateway::format_compact_tool_signature(&CompactToolSpec {
            name: name.to_owned(),
            description: Some(description.to_owned()),
            input_schema: Some(schema),
            enabled_when: None,
        })
    }
}
