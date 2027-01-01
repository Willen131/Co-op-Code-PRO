//! Shared flat form elicitation for ACP and OpenCode. Only question strings
//! enter the live-input path. Recover JSON types against the original schema.
use super::*;
use std::collections::HashSet;

mod choices;
mod pairing;

pub(in crate::provider_execution) fn is_form(params: &Value) -> bool {
    params.get("mode").is_none_or(|m| m == "form")
        && params["url"].is_null()
        && params["requestedSchema"]["type"] == "object"
}

pub(in crate::provider_execution) async fn ask(
    job: &Job,
    state: &mut Turn<'_>,
    params: &Value,
) -> Result<Option<Value>> {
    let Some(questions) = form_questions(params) else {
        return Ok(None);
    };
    let Ok(normalized) = questions::normalize_questions(&questions) else {
        tracing::warn!("Elicitation form violates question bounds");
        return Ok(None);
    };
    let Some(answers) = questions::ask_normalized(job, state, normalized).await? else {
        return Ok(None);
    };
    let reply = content(params, &questions, &answers.fields);
    if reply.is_none() {
        tracing::warn!("Elicitation answers did not satisfy the requested schema");
    }
    Ok(reply)
}

fn sensitive(spec: &Value) -> bool {
    ["isSecret", "secret", "sensitive", "writeOnly", "hidden"]
        .iter()
        .any(|key| spec[*key] == true)
        || matches!(
            spec["format"].as_str(),
            Some("password" | "secret" | "token")
        )
}

pub(in crate::provider_execution) fn form_questions(params: &Value) -> Option<Value> {
    match render(params) {
        Ok(questions) => Some(questions),
        Err(reason) => {
            // Never log the raw schema. Even defaults can contain credentials.
            tracing::warn!(reason, "Cannot render elicitation form");
            None
        }
    }
}

fn render(params: &Value) -> std::result::Result<Value, &'static str> {
    let schema = &params["requestedSchema"];
    if !is_form(params) || sensitive(params) || sensitive(schema) {
        return Err("external, sensitive or non-object form");
    }
    let properties = schema["properties"]
        .as_object()
        .ok_or("invalid properties")?;
    if !(1..=64).contains(&properties.len()) {
        return Err("property count outside 1..=64");
    }
    let mut required = HashSet::new();
    if let Some(keys) = schema.get("required") {
        for key in keys.as_array().ok_or("invalid required list")? {
            let id = key.as_str().ok_or("invalid required id")?;
            if !properties.contains_key(id) || !required.insert(id) {
                return Err("unknown or duplicate required id");
            }
        }
    }
    let mut questions = Vec::with_capacity(properties.len());
    for (id, spec) in properties {
        if id.trim().is_empty()
            || id.len() > 256
            || sensitive(spec)
            || matches!(
                id.to_ascii_lowercase().as_str(),
                "password" | "secret" | "token" | "apikey" | "api_key" | "access_token"
            )
        {
            return Err("unsafe or invalid field");
        }
        let mut q = render_field(id, spec, required.contains(id.as_str()))?;
        if let Some(default) = spec.get("default") {
            let initial = encode_default(spec, default).ok_or("unsupported field default")?;
            let key = if spec["type"] == "array" {
                "initialAnswers"
            } else {
                "initialAnswer"
            };
            q[key] = initial;
        }
        questions.push(q);
    }
    pairing::merge(&mut questions, &schema["properties"]).ok_or("invalid associated field")?;
    if let Some(message) = params["message"].as_str().filter(|s| !s.trim().is_empty())
        && let Some(first) = questions.first_mut()
    {
        let prompt = first["question"].as_str().ok_or("missing question")?;
        if message.len() + prompt.len() + 2 > 8192 {
            return Err("form message too long");
        }
        first["question"] = json!(format!("{message}\n\n{prompt}"));
    }
    Ok(Value::Array(questions))
}

fn bound(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| u32::try_from(*n).is_ok())
}

fn render_field(
    id: &str,
    spec: &Value,
    required: bool,
) -> std::result::Result<Value, &'static str> {
    let multi = spec["type"] == "array";
    let field = if multi {
        choices::Choices::parse(spec).ok_or("unsupported array constraint")?;
        let items = &spec["items"];
        if items["type"] != "string" && !choices::enumerated(items) {
            return Err("unsupported array item type");
        }
        items
    } else {
        spec
    };
    match field["type"].as_str() {
        Some("boolean" | "string" | "integer" | "number") => {}
        None if field.get("type").is_none() && choices::enumerated(field) => {}
        _ => return Err("unsupported scalar type"),
    }
    let choices =
        choices::Choices::parse(field).ok_or("invalid or unsafe alternatives or pattern")?;
    let title = spec["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(id);
    let mut prompt = title.to_owned();
    if let Some(desc) = spec["description"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        prompt.push('\n');
        prompt.push_str(desc);
    }
    if prompt.len() > 8192 {
        return Err("question too long");
    }
    let mut question = json!({"id":id,"header":title,"question":prompt,
        "required":required,"multiSelect":multi,
        "allowCustomAnswer":choices.options.is_empty() || choices.free.is_some(),"options":choices.options});
    if let Some(free) = choices.free {
        custom_text_constraints(&mut question, field, free)?;
        if multi {
            question["customValuesByLine"] = json!(true);
        }
    } else if !choices::enumerated(field)
        && matches!(field["type"].as_str(), Some("integer" | "number"))
    {
        if field.get("pattern").is_some() {
            return Err("unexpected numeric pattern");
        }
        question["customType"] = field["type"].clone();
        for key in ["minimum", "maximum"] {
            if let Some(value) = field.get(key) {
                question[key] = value.clone();
            }
        }
    }
    if multi {
        let min = spec
            .get("minItems")
            .map_or(Some(0), bound)
            .ok_or("invalid minItems")?;
        let max = spec
            .get("maxItems")
            .map_or(Some(u64::MAX), bound)
            .ok_or("invalid maxItems")?;
        if max == 0 || min > max || (choices.free.is_none() && min > choices.options.len() as u64) {
            return Err("unreachable array bounds");
        }
        for (source, dest) in [("minItems", "minSelections"), ("maxItems", "maxSelections")] {
            if let Some(bound) = spec.get(source) {
                question[dest] = bound.clone();
            }
        }
    }
    Ok(question)
}

fn custom_text_constraints(
    question: &mut Value,
    field: &Value,
    free: &Value,
) -> std::result::Result<(), &'static str> {
    let mut min = None;
    let mut max = None;
    for source in [free, field] {
        if let Some(pattern) = source.get("pattern") {
            if question.get("customPattern").is_none() {
                question["customPattern"] = pattern.clone();
            } else if question["customPattern"] != *pattern {
                question["additionalPattern"] = pattern.clone();
            }
        }
        if let Some(value) = source.get("minLength") {
            min = min.max(Some(bound(value).ok_or("invalid minLength")?));
        }
        if let Some(value) = source.get("maxLength") {
            let n = bound(value).ok_or("invalid maxLength")?;
            max = Some(max.map_or(n, |limit: u64| limit.min(n)));
        }
    }
    if min.zip(max).is_some_and(|(lo, hi)| lo > hi) {
        return Err("incompatible string bounds");
    }
    if let Some(n) = min {
        question["minCustomLength"] = json!(n);
    }
    if let Some(n) = max {
        question["maxCustomLength"] = json!(n);
    }
    Ok(())
}

// Commit must reject a bad number while the user can still correct it.
// Reuse the exact wire decoder, including integer and exponent semantics.
pub(crate) fn valid_number(question: &Value, text: &str) -> bool {
    let Some(kind) = question.get("customType") else {
        return true;
    };
    if !matches!(kind.as_str(), Some("integer" | "number")) {
        return false;
    }
    let mut spec = json!({"type":kind});
    for key in ["minimum", "maximum"] {
        if let Some(value) = question.get(key) {
            spec[key] = value.clone();
        }
    }
    typed_answer(&spec, &json!(text)).is_some()
}

fn encode_default(spec: &Value, default: &Value) -> Option<Value> {
    let initial = if spec["type"] == "array" {
        let items = default.as_array()?;
        if items.len() > 128 {
            return None;
        }
        Value::Array(
            items
                .iter()
                .map(|item| scalar_wire(&spec["items"], item).map(Value::String))
                .collect::<Option<_>>()?,
        )
    } else {
        Value::String(scalar_wire(spec, default)?)
    };
    (typed_answer(spec, &initial)? == *default).then_some(initial)
}

fn within_length(spec: &Value, len: usize, min: &str, max: &str) -> Option<()> {
    if let Some(bound) = spec.get(min)
        && (len as u64) < bound.as_u64()?
    {
        return None;
    }
    if let Some(bound) = spec.get(max)
        && (len as u64) > bound.as_u64()?
    {
        return None;
    }
    Some(())
}

fn scalar_wire(spec: &Value, value: &Value) -> Option<String> {
    // Array items with titled alternatives may omit their common type.
    let kind = match spec.get("type") {
        Some(kind) => kind.as_str()?,
        None if value.is_boolean() => "boolean",
        None if value.is_number() => "number",
        None => "string",
    };
    match kind {
        "boolean" => Some(value.as_bool()?.to_string()),
        "string" => {
            let text = value.as_str()?;
            within_length(spec, text.chars().count(), "minLength", "maxLength")?;
            Some(text.to_owned())
        }
        "integer" | "number" => {
            if kind == "integer" && !(value.is_i64() || value.is_u64()) {
                return None;
            }
            let number = value.as_f64()?;
            if let Some(min) = spec.get("minimum")
                && number < min.as_f64()?
            {
                return None;
            }
            if let Some(max) = spec.get("maximum")
                && number > max.as_f64()?
            {
                return None;
            }
            Some(value.to_string())
        }
        _ => None,
    }
}

fn typed_answer(spec: &Value, raw: &Value) -> Option<Value> {
    let multi = spec["type"] == "array";
    let field = if multi { &spec["items"] } else { spec };
    let choices = choices::Choices::parse(field)?;
    if !multi {
        return choices.decode(field, raw);
    }
    let items = raw.as_array()?;
    within_length(spec, items.len(), "minItems", "maxItems")?;
    let mut seen = HashSet::new();
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        if !seen.insert(item.as_str()?) {
            return None;
        }
        values.push(choices.decode(field, item)?);
    }
    Some(Value::Array(values))
}

pub(in crate::provider_execution) fn content(
    params: &Value,
    questions: &Value,
    fields: &Value,
) -> Option<Value> {
    let mut out = json!({});
    for q in questions.as_array()? {
        let id = q["id"].as_str()?;
        let spec = &params["requestedSchema"]["properties"][id];
        let raw = &fields[id];
        if raw.is_null() || raw.as_array().is_some_and(Vec::is_empty) || raw == "" {
            if q["required"] == true {
                return None;
            }
            continue;
        }
        if q["pairedOptions"] == true {
            pairing::split(q, &params["requestedSchema"]["properties"], raw, &mut out)?;
        } else {
            out[id] = typed_answer(spec, raw)?;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests;
