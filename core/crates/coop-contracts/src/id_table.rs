use std::collections::HashMap;

use serde_json::{Map, Number, Value};

use crate::ContractsError;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum IdKey {
    String(String),
    Number(String),
}

impl IdKey {
    fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::String(s) => Some(Self::String(s.clone())),
            Value::Number(n) => Some(Self::Number(n.to_string())),
            _ => None,
        }
    }
}

fn is_id_key(key: &str) -> bool {
    key == "id" || key.ends_with("Id")
}

fn is_id_list_key(key: &str) -> bool {
    key.ends_with("Ids")
}

fn intern_scalar(
    value: &Value,
    ids: &mut Vec<Value>,
    index: &mut HashMap<IdKey, usize>,
) -> Value {
    let Some(key) = IdKey::from_value(value) else {
        return value.clone();
    };
    let pos = match index.get(&key) {
        Some(&existing) => existing,
        None => {
            let next = ids.len();
            ids.push(value.clone());
            index.insert(key, next);
            next
        }
    };
    Value::Number(Number::from(pos))
}

fn intern_record(
    record: &Map<String, Value>,
    ids: &mut Vec<Value>,
    index: &mut HashMap<IdKey, usize>,
    recurse_item: bool,
) -> Map<String, Value> {
    let mut out = Map::with_capacity(record.len());
    for (key, value) in record {
        let mapped = if is_id_key(key) {
            intern_scalar(value, ids, index)
        } else if is_id_list_key(key) {
            match value {
                Value::Array(items) => {
                    Value::Array(items.iter().map(|v| intern_scalar(v, ids, index)).collect())
                }
                _ => value.clone(),
            }
        } else if recurse_item && key == "item" {
            match value {
                Value::Object(nested) => Value::Object(intern_record(nested, ids, index, false)),
                _ => value.clone(),
            }
        } else {
            value.clone()
        };
        out.insert(key.clone(), mapped);
    }
    out
}

/// Interns `String` and `Number` IDs in container children + 1-level `item` objects.
pub fn intern_record_ids(container: &Map<String, Value>, ids: &mut Vec<Value>) -> Map<String, Value> {
    let mut index = HashMap::new();
    for (pos, existing) in ids.iter().enumerate() {
        if let Some(key) = IdKey::from_value(existing) {
            index.entry(key).or_insert(pos);
        }
    }
    let mut out = Map::with_capacity(container.len());
    for (key, value) in container {
        let mapped = match value {
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| match item {
                        Value::Object(obj) => Value::Object(intern_record(obj, ids, &mut index, true)),
                        _ => item.clone(),
                    })
                    .collect(),
            ),
            Value::Object(obj) => Value::Object(intern_record(obj, ids, &mut index, true)),
            _ => value.clone(),
        };
        out.insert(key.clone(), mapped);
    }
    out
}

fn expand_scalar(value: &mut Value, ids: &[Value]) -> Result<(), ContractsError> {
    let Some(num) = value.as_number() else {
        return Ok(());
    };
    let Some(idx) = num.as_u64().and_then(|n| usize::try_from(n).ok()) else {
        return Err(ContractsError::IdTableOutOfBounds {
            index: num.to_string(),
            table_len: ids.len(),
        });
    };
    let Some(resolved) = ids.get(idx) else {
        return Err(ContractsError::IdTableOutOfBounds {
            index: idx.to_string(),
            table_len: ids.len(),
        });
    };
    *value = resolved.clone();
    Ok(())
}

fn expand_record(
    record: &mut Map<String, Value>,
    ids: &[Value],
    recurse_item: bool,
) -> Result<(), ContractsError> {
    for (key, value) in record.iter_mut() {
        if is_id_key(key) {
            if value.is_number() {
                expand_scalar(value, ids)?;
            }
        } else if is_id_list_key(key) {
            if let Value::Array(items) = value {
                for entry in items.iter_mut() {
                    if entry.is_number() {
                        expand_scalar(entry, ids)?;
                    }
                }
            }
        } else if recurse_item
            && key == "item"
            && let Value::Object(nested) = value
        {
            expand_record(nested, ids, false)?;
        }
    }
    Ok(())
}

/// Expands integer indices in container children + 1-level `item` objects using `ids`.
pub fn expand_record_ids(
    container: &mut Map<String, Value>,
    ids: &[Value],
) -> Result<(), ContractsError> {
    for value in container.values_mut() {
        match value {
            Value::Array(items) => {
                for item in items.iter_mut() {
                    if let Value::Object(obj) = item {
                        expand_record(obj, ids, true)?;
                    }
                }
            }
            Value::Object(obj) => expand_record(obj, ids, true)?,
            _ => {}
        }
    }
    Ok(())
}

/// Strips `idTable: true` and attaches top-level `ids` array matching `withRecordIdTable`.
pub fn encode_with_id_table(root: &Value, container_key: Option<&str>) -> Value {
    let Some(obj) = root.as_object() else {
        return root.clone();
    };
    if obj.get("idTable").and_then(Value::as_bool) != Some(true) {
        return root.clone();
    }
    let mut rest = obj.clone();
    rest.remove("idTable");
    let mut ids = Vec::new();
    match container_key {
        None => {
            let mut interned = intern_record_ids(&rest, &mut ids);
            interned.insert(String::from("ids"), Value::Array(ids));
            Value::Object(interned)
        }
        Some(key) => {
            let Some(Value::Object(target)) = rest.get(key) else {
                return Value::Object(rest);
            };
            let interned = intern_record_ids(target, &mut ids);
            rest.insert(key.to_owned(), Value::Object(interned));
            rest.insert(String::from("ids"), Value::Array(ids));
            Value::Object(rest)
        }
    }
}

/// Consumes top-level `ids` array and expands referenced IDs in place.
pub fn decode_with_id_table(
    root: &mut Value,
    container_key: Option<&str>,
) -> Result<(), ContractsError> {
    let Some(obj) = root.as_object_mut() else {
        return Ok(());
    };
    let Some(Value::Array(ids)) = obj.remove("ids") else {
        return Ok(());
    };
    match container_key {
        None => expand_record_ids(obj, &ids),
        Some(key) => {
            if let Some(Value::Object(target)) = obj.get_mut(key) {
                expand_record_ids(target, &ids)?;
            }
            Ok(())
        }
    }
}
