//! @layer L2
//! @purpose Main-turn vision image offload policy, model vision detection and delegation placeholder
//! @invariants Zero panics; matches visionOffload.ts model heuristics and placeholder directives
//! @public-surface VisionOffloadDecisionInput, OffloadedImageDescriptor, FormatOffloadedImagePlaceholderInput, should_offload_main_turn_images, model_supports_vision_input, format_offloaded_image_placeholder

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionOffloadDecisionInput {
    pub has_image_attachments: bool,
    pub main_model_supports_vision: bool,
    pub delegated_presets_support_vision: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OffloadedImageDescriptor {
    pub attachment_id: String,
    pub name: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatOffloadedImagePlaceholderInput {
    pub images: Vec<OffloadedImageDescriptor>,
    pub main_model_supports_vision: bool,
    pub vision_delegated_preset_ids: Vec<String>,
    pub available_vision_preset_ids: Vec<String>,
}

struct VisionRegexes {
    explicit_vision_tag: Regex,
    explicit_multimodal: Regex,
    text_only: Regex,
    text_only_unless_vision: Regex,
}

fn vision_regexes() -> Option<&'static VisionRegexes> {
    static RE: OnceLock<Option<VisionRegexes>> = OnceLock::new();
    RE.get_or_init(|| {
        Some(VisionRegexes {
            explicit_vision_tag: Regex::new(r"(?:vision|[-_]vl|vl-|omni|multimodal|internvl)").ok()?,
            explicit_multimodal: Regex::new(
                r"(?:claude-(?:3|4|5|opus|sonnet|haiku)|gpt-(?:4o|4\.1|4-turbo|5|6)|gemini|grok-(?:2-vision|3|4|build)|o4-mini|composer-|pixtral|llava|minicpm-v|qwen(?:2|2\.5)?-vl|glm-4(?:\.5)?v)",
            )
            .ok()?,
            text_only: Regex::new(
                r"(?:o1-mini|o3-mini|qwen(?:2\.5|3)?-coder|codestral|starcoder|glm-4-(?:flash|air|plus)|glm-4\.5-air|minimax-m)",
            )
            .ok()?,
            text_only_unless_vision: Regex::new(r"(?:deepseek|kimi-k2|mimo-)").ok()?,
        })
    })
    .as_ref()
}

fn matches_glm_467_non_v(normalized: &str) -> bool {
    for needle in ["glm-4.6", "glm-4.7"] {
        let mut start = 0;
        while let Some(rel) = normalized[start..].find(needle) {
            let after = start + rel + needle.len();
            if !normalized[after..].starts_with('v') {
                return true;
            }
            start = after;
        }
    }
    false
}

fn matches_o3_non_mini(normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    let mut start = 0;
    while let Some(rel) = normalized[start..].find("o3") {
        let idx = start + rel;
        let after = idx + 2;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
        if left_ok && right_ok && !normalized[after..].starts_with("-mini") {
            return true;
        }
        start = after;
    }
    false
}

pub fn should_offload_main_turn_images(input: &VisionOffloadDecisionInput) -> bool {
    input.has_image_attachments
        && (input.delegated_presets_support_vision || !input.main_model_supports_vision)
}

pub fn model_supports_vision_input(model: &str, supports_vision: Option<bool>) -> bool {
    if let Some(explicit) = supports_vision {
        return explicit;
    }
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if normalized.contains("text-only") {
        return false;
    }
    let Some(re) = vision_regexes() else {
        return true;
    };
    let has_explicit_vision_tag = re.explicit_vision_tag.is_match(&normalized);
    if !has_explicit_vision_tag {
        if re.text_only_unless_vision.is_match(&normalized) {
            return false;
        }
        if re.text_only.is_match(&normalized) || matches_glm_467_non_v(&normalized) {
            return false;
        }
    }
    if has_explicit_vision_tag
        || re.explicit_multimodal.is_match(&normalized)
        || matches_o3_non_mini(&normalized)
    {
        return true;
    }
    true
}

fn dedupe_trimmed_strings<S: AsRef<str>>(values: &[S]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for raw in values {
        let trimmed = raw.as_ref().trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

pub fn format_offloaded_image_placeholder(input: &FormatOffloadedImagePlaceholderInput) -> String {
    if input.images.is_empty() {
        return String::new();
    }
    let raw_ids: Vec<&str> = input
        .images
        .iter()
        .map(|img| img.attachment_id.as_str())
        .collect();
    let attachment_ids = dedupe_trimmed_strings(&raw_ids);
    let ids_json = serde_json::to_string(&attachment_ids).unwrap_or_else(|_| String::from("[]"));
    let vision_delegated_ids = dedupe_trimmed_strings(&input.vision_delegated_preset_ids);
    let available_vision_ids = dedupe_trimmed_strings(&input.available_vision_preset_ids);

    let mut lines = vec![String::from(
        "[Attached images withheld from this turn's direct model input]",
    )];
    for img in &input.images {
        lines.push(format!(
            "- attachmentId: {} | name: {} | mimeType: {}",
            img.attachment_id, img.name, img.mime_type
        ));
    }

    if !vision_delegated_ids.is_empty() {
        let preset_list = vision_delegated_ids
            .iter()
            .map(|id| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "Pass `attachmentIds: {ids_json}` to `delegate_task` for the delegated vision preset(s): {preset_list}. Do not forward images to text-only presets."
        ));
    } else if !input.main_model_supports_vision {
        if !available_vision_ids.is_empty() {
            let preset_list = available_vision_ids
                .iter()
                .map(|id| format!("\"{id}\""))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "The current main model does not support direct image input. Delegate image inspection via `delegate_task` with `attachmentIds: {ids_json}` to an available vision preset ({preset_list})."
            ));
        } else {
            lines.push(String::from(
                "The current main model does not support direct image input, and no vision preset is available. Tell the user to switch to a multimodal model or invoke `*vision` to inspect these images.",
            ));
        }
    } else {
        lines.push(format!(
            "If delegating image inspection, pass `attachmentIds: {ids_json}` to a vision-capable preset via `delegate_task`."
        ));
    }

    lines.join("\n")
}
