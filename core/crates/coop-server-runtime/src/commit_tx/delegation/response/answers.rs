//! The provider reads the same answer values written by this transaction.
//! Reject malformed replies before consuming the request or publishing an outbox effect.
use super::{Result, Value, key, reject};
use crate::provider_execution::native::elicitation::valid_number;
use crate::provider_execution::native::questions::{custom_pattern, is_custom_placeholder};
use serde_json::Map;
use std::collections::HashSet;

type Fields = Map<String, Value>;

pub(super) fn validate_answers(
    item: &Value,
    answers: &mut Value,
    fields: &Fields,
) -> Result<Option<Value>> {
    let answers = answers
        .as_object_mut()
        .ok_or_else(|| reject("invalid answers"))?;
    // Some older clients send the Codex wire envelope around each answer.
    for raw in answers.values_mut() {
        if let Some(list) = raw.get_mut("answers") {
            *raw = list.take();
        }
    }
    let questions = item["questions"]
        .as_array()
        .filter(|questions| !questions.is_empty())
        .ok_or_else(|| reject("missing questions"))?;
    let private = with_references(questions, answers, fields)?;
    let answers = private.as_ref().unwrap_or(answers);
    let mut ids = HashSet::new();
    for question in questions {
        let id = key(question, "id")?;
        if !ids.insert(id) {
            return Err(reject("ambiguous question id"));
        }
        let values = match answers.get(id) {
            None => &[][..],
            Some(Value::Array(values)) => values.as_slice(),
            Some(value) => std::slice::from_ref(value),
        };
        validate_question(question, values)?;
    }
    if answers.keys().any(|id| !ids.contains(id.as_str())) {
        return Err(reject("answer references an unknown question"));
    }
    Ok(private.map(Value::Object))
}

// Only the live provider protocol needs local references. Keep them out of the
// persisted question, its resolution and all other client-visible events.
fn with_references(
    questions: &[Value],
    answers: &Fields,
    fields: &Fields,
) -> Result<Option<Fields>> {
    let Some(attachments) = fields.get("attachmentsByQuestionId") else {
        return Ok(None);
    };
    let references = fields.get("questionAttachmentReferences");
    let mut private = None;
    for (id, files) in attachments
        .as_object()
        .ok_or_else(|| reject("invalid attachments"))?
    {
        if files
            .as_array()
            .ok_or_else(|| reject("invalid attachments"))?
            .is_empty()
        {
            continue;
        }
        let question = questions
            .iter()
            .find(|q| q["id"] == id.as_str())
            .ok_or_else(|| reject("unknown attachment question"))?;
        if question["allowCustomAnswer"] == false {
            return Err(reject("attachments require custom answers"));
        }
        let reference = references
            .and_then(|map| map[id].as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| reject("unverified question attachments"))?;
        let raw = private
            .get_or_insert_with(|| answers.clone())
            .entry(id)
            .or_insert_with(|| Value::Array(Vec::new()));
        attach(question, raw, reference)?;
    }
    Ok(private)
}

fn choices(question: &Value) -> HashSet<&str> {
    question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| !is_custom_placeholder(question, option))
        .filter_map(|option| {
            option["value"]
                .as_str()
                .or_else(|| option["label"].as_str())
        })
        .collect()
}

fn attach(question: &Value, raw: &mut Value, reference: &str) -> Result {
    let choices = choices(question);
    let values = match &mut *raw {
        Value::Array(values) => values.as_mut_slice(),
        value => std::slice::from_mut(value),
    };
    for value in values.iter_mut().rev() {
        let Value::String(text) = value else {
            return Err(reject("answers must be non-blank strings"));
        };
        if text.trim().is_empty() {
            return Err(reject("answers must be non-blank strings"));
        }
        if !choices.contains(text.as_str()) {
            text.push('\n');
            text.push_str(reference);
            return Ok(());
        }
    }
    let reference = Value::String(reference.to_owned());
    if let Value::Array(values) = raw {
        values.push(reference);
    } else {
        *raw = Value::Array(vec![raw.take(), reference]);
    }
    Ok(())
}

fn validate_question(question: &Value, values: &[Value]) -> Result {
    if values.is_empty() {
        return if question["required"] == false {
            Ok(())
        } else {
            Err(reject("answer each required question"))
        };
    }
    if values.len() > 1 && question["multiSelect"] != true {
        return Err(reject("multiple answers to single question"));
    }
    let options = question["options"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let choices = choices(question);
    // A schema can constrain both the common string and its free-text branch.
    let patterns = ["customPattern", "additionalPattern"]
        .into_iter()
        .filter_map(|key| question.get(key))
        .map(|p| {
            p.as_str()
                .and_then(custom_pattern)
                .ok_or_else(|| reject("invalid answer pattern"))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut seen = HashSet::new();
    let mut custom = 0;
    for value in values {
        let text = value
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| reject("answers must be non-blank strings"))?;
        // Option IDs (including MSP labels) are exact wire values, not display text.
        if !seen.insert(text) {
            return Err(reject("duplicate answer"));
        }
        if choices.contains(text) {
            continue;
        }
        if question["allowCustomAnswer"] == false {
            return Err(reject("invalid choice"));
        }
        validate_custom(question, text, &patterns)?;
        custom += 1;
    }
    validate_count(question, options, values.len() - custom, custom)
}

fn validate_custom(question: &Value, text: &str, patterns: &[regex::Regex]) -> Result {
    let min = question["minCustomLength"].as_u64();
    let max = question["maxCustomLength"].as_u64();
    if min.is_some() || max.is_some() {
        let length = text.chars().count() as u64;
        if let Some(limit) = min
            && length < limit
        {
            return Err(reject(format!(
                "custom answer requires at least {limit} characters"
            )));
        }
        if let Some(limit) = max
            && length > limit
        {
            return Err(reject(format!("custom answer exceeds {limit} characters")));
        }
    }
    if patterns.iter().any(|regex| !regex.is_match(text)) {
        return Err(reject("custom answer does not match the required pattern"));
    }
    if !valid_number(question, text) {
        return Err(reject(
            "answer must be a number matching the requested type and range",
        ));
    }
    Ok(())
}

fn validate_count(question: &Value, options: &[Value], selected: usize, custom: usize) -> Result {
    let paired = question["pairedOptions"] == true;
    let exclusive = question["allowCustomAnswerWithOptions"] == false;
    if custom > 1 && (paired || exclusive) {
        return Err(reject("provide only one custom answer"));
    }
    if selected == 0 && question["requireOption"] == true {
        return Err(reject("select at least one of the offered options"));
    }
    if exclusive && custom > 0 {
        if selected > 0 {
            return Err(reject(
                "choose either listed options or a custom answer, not both",
            ));
        }
        // MSP freeText is an alternative to the entire bounded selection.
        return Ok(());
    }
    let count = if paired && selected == 0 {
        // Optional primary properties are omitted when only the companion text is supplied.
        if question["required"] == false {
            return Ok(());
        }
        if !options.iter().any(|option| option["isOther"] == true) {
            return Err(reject("select at least one of the offered options"));
        }
        1
    } else if paired {
        selected
    } else {
        selected + custom
    } as u64;
    if let Some(min) = question["minSelections"].as_u64()
        && count < min
    {
        return Err(reject(format!("select at least {min} answers")));
    }
    if let Some(max) = question["maxSelections"].as_u64()
        && count > max
    {
        return Err(reject(format!("select at most {max} answers")));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
