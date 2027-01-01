//! Borrowed wire-field selection and command diagnostics.
use super::*;

/// Evaluates whether a `command_execution` item indicates failure.
/// Consults output text ONLY when `exitCode` is absent (`WireProjection.ts:180-182`).
pub fn command_indicates_failure(item: &Map<String, Value>) -> bool {
    if item.get("status").and_then(Value::as_str) == Some("failed") {
        return true;
    }
    if let Some(code) = item.get("exitCode").and_then(Value::as_i64) {
        return code != 0;
    }
    if item
        .get("outputIndicatesFailure")
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let Some(output) = item.get("output").and_then(Value::as_str) else {
        return false;
    };
    let bytes = output.as_bytes();
    bytes.iter().enumerate().any(|(i, first)| {
        let matches = |needle: &[u8]| {
            bytes[i..].get(..needle.len()).is_some_and(|s| s.eq_ignore_ascii_case(needle))
        };
        match first.to_ascii_lowercase() {
            b'c' => matches(b"command failed"),
            b'e' => matches(b"exit code ") || matches(b"error:"),
            b'f' => matches(b"fatal:"),
            b't' => matches(b"traceback (most recent call last)"),
            _ => false,
        }
    })
}

/// Caps `files` at `MAX_WIRE_CHECKPOINT_FILES = 200` and populates `filesTotal`.
pub fn cap_checkpoint_files(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return value.clone();
    };
    if obj.get("filesTotal").is_some_and(|v| !v.is_null()) {
        return value.clone();
    }
    let Some(files) = obj.get("files").and_then(Value::as_array) else {
        return value.clone();
    };
    if files.len() <= MAX_WIRE_CHECKPOINT_FILES {
        return value.clone();
    }
    let mut additions: i64 = 0;
    let mut deletions: i64 = 0;
    for f in files {
        additions += f.get("additions").and_then(Value::as_i64).unwrap_or(0);
        deletions += f.get("deletions").and_then(Value::as_i64).unwrap_or(0);
    }
    let mut out = excluding(obj, &["files"]);
    out.insert(
        String::from("files"),
        Value::Array(files[..MAX_WIRE_CHECKPOINT_FILES].to_vec()),
    );
    out.insert(
        String::from("filesTotal"),
        json!({
            "count": files.len(),
            "additions": additions,
            "deletions": deletions,
        }),
    );
    Value::Object(out)
}


pub(super) fn excluding(obj: &Map<String, Value>, skip: &[&str]) -> Map<String, Value> {
    obj.iter()
        .filter(|(key, _)| !skip.contains(&key.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub(super) fn bounded_fields(obj: &Map<String, Value>, keys: &[&str]) -> Value {
    let mut out = excluding(obj, keys);
    for &key in keys {
        if let Some(value) = obj.get(key) {
            let bounded = match value {
                Value::String(s) => Value::String(truncate_for_transport(s, MAX_DETAIL_STRING_BYTES).0),
                other => other.clone(),
            };
            out.insert(key.to_owned(), bounded);
        }
    }
    Value::Object(out)
}

#[derive(Default)]
pub(super) struct JsonPrefix(Vec<u8>);

impl JsonPrefix {
    pub(super) fn as_str(&self) -> &str {
        match std::str::from_utf8(&self.0) {
            Ok(s) => s,
            Err(e) => std::str::from_utf8(&self.0[..e.valid_up_to()]).unwrap_or_default(),
        }
    }
}

impl std::io::Write for JsonPrefix {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(MAX_DYNAMIC_VALUE_BYTES - self.0.len());
        self.0.extend_from_slice(&buf[..n]);
        if n < buf.len() {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
