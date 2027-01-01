//! Keep each choice's original JSON scalar alongside the displayed wire string.
//! Free branches and nested enums make a positional lookup in oneOf unreliable.
use super::*;

#[derive(Default)]
pub(super) struct Choices<'a> {
    pub options: Vec<Value>,
    originals: Vec<&'a Value>,
    pub free: Option<&'a Value>,
    pattern: Option<regex::Regex>,
    free_pattern: Option<regex::Regex>,
}

pub(super) fn enumerated(spec: &Value) -> bool {
    ["enum", "oneOf", "anyOf"]
        .iter()
        .any(|key| spec.get(*key).is_some())
}

fn unsupported(spec: &Value) -> bool {
    ["allOf", "$ref", "not", "if", "then", "else"]
        .iter()
        .any(|key| spec.get(*key).is_some())
        || sensitive(spec)
        || ["minLength", "maxLength"]
            .iter()
            .any(|key| spec.get(*key).is_some_and(|v| bound(v).is_none()))
        || ["minimum", "maximum"]
            .iter()
            .any(|key| spec.get(*key).is_some_and(|v| !v.is_number()))
        || spec["minimum"]
            .as_f64()
            .zip(spec["maximum"].as_f64())
            .is_some_and(|(min, max)| min > max)
}

fn is_free(item: &Value) -> bool {
    item["type"] == "string"
        && !enumerated(item)
        && item.get("const").is_none()
        && item.get("value").is_none()
}

impl<'a> Choices<'a> {
    pub fn parse(spec: &'a Value) -> Option<Self> {
        if !spec.is_object() || unsupported(spec) || spec.get("const").is_some() {
            return None;
        }
        let mut choices = Self::default();
        if spec.get("pattern").is_some() {
            choices.pattern = Some(pattern(spec)?);
        }
        if !enumerated(spec) {
            if spec["type"] == "boolean" {
                choices.options = vec![
                    json!({"label":"True","value":"true"}),
                    json!({"label":"False","value":"false"}),
                ];
            } else if spec["type"] == "string" {
                choices.free = Some(spec);
            }
            return Some(choices);
        }
        if spec["type"] == "array" {
            return None;
        }
        choices.collect(spec, spec)?;
        Some(choices)
    }

    fn collect(&mut self, spec: &'a Value, group: &'a Value) -> Option<()> {
        let mut sources = ["enum", "oneOf", "anyOf"]
            .into_iter()
            .filter_map(|s| group.get(s));
        let entries = sources.next()?.as_array()?;
        if sources.next().is_some() || !(1..=128).contains(&entries.len()) {
            return None;
        }
        if let Some(names) = group.get("enumNames")
            && (names.as_array()?.len() != entries.len()
                || !names.as_array()?.iter().all(Value::is_string))
        {
            return None;
        }
        let nested = !std::ptr::eq(spec, group);
        let group_pattern = if nested && group.get("pattern").is_some() {
            Some(pattern(group)?)
        } else {
            None
        };
        let alternatives = group.get("enum").is_none();
        let mixed = alternatives && entries.iter().any(is_free);
        for (index, item) in entries.iter().enumerate() {
            if unsupported(item) || (alternatives && !item.is_object()) {
                return None;
            }
            if alternatives && is_free(item) {
                if (spec.get("type").is_some() && spec["type"] != "string")
                    || self.free.replace(item).is_some()
                {
                    return None;
                }
                if item.get("pattern").is_some() {
                    self.free_pattern = Some(pattern(item)?);
                }
                continue;
            }
            if alternatives
                && item.get("enum").is_some()
                && item.get("const").is_none()
                && item.get("value").is_none()
            {
                self.collect(spec, item)?;
                continue;
            }
            if enumerated(item) || item.get("pattern").is_some() {
                return None;
            }
            let original = match (item.get("const"), item.get("value")) {
                (Some(value), None) | (None, Some(value)) => value,
                (None, None) if !item.is_object() => item,
                _ => return None,
            };
            let value = scalar_wire(spec, original)?;
            if self
                .pattern
                .iter()
                .chain(&group_pattern)
                .any(|re| !re.is_match(&value))
            {
                return None;
            }
            if nested {
                scalar_wire(group, original)?;
            }
            if item.is_object() {
                scalar_wire(item, original)?;
            }
            let title = item
                .get("title")
                .or_else(|| item.get("label"))
                .or_else(|| group["enumNames"].get(index));
            let label = match title {
                Some(title) => title.as_str()?,
                None if !alternatives && !item.is_object() => &value,
                None if original.is_string() && (group.get("anyOf").is_none() || mixed) => &value,
                None => return None,
            };
            let description = item["description"].as_str().unwrap_or_default();
            if label.trim().is_empty()
                || value.trim().is_empty()
                || value.len() > 8192
                || label.len() > 8192
                || description.len() > 8192
                || self.options.len() >= 128
                || self.options.iter().any(|o| {
                    o["value"] == value || o["label"].as_str().map(str::trim) == Some(label.trim())
                })
            {
                return None;
            }
            let mut option = json!({"value":value,"label":label,"description":description});
            if item["isOther"] == true {
                option["isOther"] = json!(true);
            }
            self.options.push(option);
            self.originals.push(original);
        }
        Some(())
    }

    pub fn decode(&self, spec: &Value, answer: &Value) -> Option<Value> {
        let text = answer.as_str()?;
        if self.pattern.as_ref().is_some_and(|re| !re.is_match(text)) {
            return None;
        }
        if enumerated(spec) {
            if let Some(index) = self.options.iter().position(|opt| opt["value"] == text) {
                return self.originals.get(index).copied().cloned();
            }
            if self
                .free_pattern
                .as_ref()
                .is_some_and(|re| !re.is_match(text))
            {
                return None;
            }
            scalar_wire(self.free?, answer)?;
            scalar_wire(spec, answer)?;
            return Some(answer.clone());
        }
        let parsed = match spec["type"].as_str()? {
            "integer" | "number" => Value::Number(text.trim().parse().ok()?),
            "boolean" => Value::Bool(text.parse().ok()?),
            "string" => answer.clone(),
            _ => return None,
        };
        scalar_wire(spec, &parsed)?;
        Some(parsed)
    }
}

fn pattern(spec: &Value) -> Option<regex::Regex> {
    questions::custom_pattern(spec["pattern"].as_str()?)
}
