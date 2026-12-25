//! Validate the JSON Schema subset used by registered MCP tools.
use coop_mcp::McpError;
use serde_json::Value;

pub(super) fn invalid(reason: impl Into<String>) -> McpError {
    McpError::InvalidRequest {
        reason: reason.into(),
    }
}

pub(super) fn validate_tool_args(schema: &Value, args: &Value) -> Result<(), McpError> {
    if !args.is_object() {
        return Err(invalid("Expected object arguments."));
    }
    validate_value(schema, args, "$")
}

fn validate_value(schema: &Value, value: &Value, path: &str) -> Result<(), McpError> {
    if schema.as_bool() == Some(true) {
        return Ok(());
    }
    if schema.as_bool() == Some(false) {
        return Err(invalid(format!("Unexpected argument at {path}.")));
    }
    let Some(map) = schema.as_object() else {
        return Ok(());
    };
    if let Some(const_val) = map.get("const")
        && value != const_val
    {
        return Err(invalid(format!("Invalid constant at {path}.")));
    }
    if let Some(enums) = map.get("enum").and_then(Value::as_array)
        && !enums.contains(value)
    {
        return Err(invalid(format!("Invalid enum value at {path}.")));
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(branches) = map.get(keyword).and_then(Value::as_array) {
            let mut matches = branches
                .iter()
                .filter(|branch| validate_value(branch, value, path).is_ok());
            if matches.next().is_none() || (keyword == "oneOf" && matches.next().is_some()) {
                return Err(invalid(format!("Value did not match {keyword} at {path}.")));
            }
        }
    }
    if let Some(ty) = map.get("type") {
        let allowed: Vec<&str> = match ty {
            Value::String(s) => vec![s.as_str()],
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        if !allowed.is_empty() && !allowed.iter().any(|t| matches_type(t, value)) {
            return Err(invalid(format!("Invalid type at {path}.")));
        }
    }
    validate_constraints(map, value, path)
}

fn matches_type(ty: &str, value: &Value) -> bool {
    match ty {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    }
}

fn validate_constraints(
    map: &serde_json::Map<String, Value>,
    value: &Value,
    path: &str,
) -> Result<(), McpError> {
    if let Some(s) = value.as_str() {
        let min_len = map.get("minLength").and_then(Value::as_u64).unwrap_or(0) as usize;
        if min_len > 0 && s.trim().is_empty() {
            return Err(invalid(format!("String at {path} must be non-empty.")));
        }
        if s.encode_utf16().count() < min_len {
            return Err(invalid(format!("String too short at {path}.")));
        }
        if let Some(max_len) = map.get("maxLength").and_then(Value::as_u64)
            && s.encode_utf16().count() > max_len as usize
        {
            return Err(invalid(format!("String exceeds maxLength at {path}.")));
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = map.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            return Err(invalid(format!("Number below minimum at {path}.")));
        }
        if let Some(max) = map.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            return Err(invalid(format!("Number exceeds maximum at {path}.")));
        }
    }
    validate_containers(map, value, path)
}

fn validate_containers(
    map: &serde_json::Map<String, Value>,
    value: &Value,
    path: &str,
) -> Result<(), McpError> {
    if let Some(arr) = value.as_array() {
        if let Some(min_items) = map.get("minItems").and_then(Value::as_u64)
            && (arr.len() as u64) < min_items
        {
            return Err(invalid(format!("Array too short at {path}.")));
        }
        if let Some(max_items) = map.get("maxItems").and_then(Value::as_u64)
            && (arr.len() as u64) > max_items
        {
            return Err(invalid(format!("Array exceeds maxItems at {path}.")));
        }
        if let Some(item_schema) = map.get("items") {
            for (idx, item) in arr.iter().enumerate() {
                validate_value(item_schema, item, &format!("{path}[{idx}]"))?;
            }
        }
    }
    if let Some(obj) = value.as_object() {
        if let Some(required) = map.get("required").and_then(Value::as_array) {
            for req in required.iter().filter_map(Value::as_str) {
                if !obj.contains_key(req) {
                    return Err(invalid(format!("Missing required tool argument `{req}`.")));
                }
            }
        }
        let props = map.get("properties").and_then(Value::as_object);
        let add_props = map.get("additionalProperties");
        for (k, v) in obj {
            let child_path = format!("{path}.{k}");
            if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                validate_value(prop_schema, v, &child_path)?;
            } else if add_props == Some(&Value::Bool(false)) {
                return Err(invalid(format!("Unsupported tool argument `{k}`.")));
            } else if let Some(extra_schema) = add_props.filter(|s| s.is_object()) {
                validate_value(extra_schema, v, &child_path)?;
            }
        }
    }
    Ok(())
}
