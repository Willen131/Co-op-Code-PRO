use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;

fn decode(payload: &Value) -> Result<(u32, Vec<u8>), &'static str> {
    const PREFIX: &str = "data:image/png;base64,";
    let count = payload["count"]
        .as_u64()
        .filter(|&n| n <= i32::MAX as u64)
        .ok_or("Invalid badge count")? as u32;
    let mut png = match payload.get("image") {
        Some(Value::Null) => Vec::new(),
        Some(Value::String(url))
            if url.len() <= 16_384
                && url.len() > PREFIX.len()
                && url
                    .get(..PREFIX.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(PREFIX)) =>
        {
            STANDARD
                .decode(&url[PREFIX.len()..])
                .map_err(|_| "Invalid badge encoding")?
        }
        _ => return Err("Invalid badge image"),
    };
    if count == 0 {
        png.clear();
    }
    Ok((count, png))
}

pub(crate) fn update(hwnd: usize, payload: &Value) -> Result<Value, &'static str> {
    let (count, png) = decode(payload)?;
    #[cfg(windows)]
    apply(hwnd, count, png);
    #[cfg(not(windows))]
    let _ = (hwnd, count, png);
    Ok(Value::Null)
}

#[cfg(windows)]
pub(crate) fn apply(hwnd: usize, count: u32, mut png: Vec<u8>) {
    unsafe extern "C" {
        fn coop_taskbar_overlay(
            hwnd: usize,
            png: *mut u8,
            size: usize,
            description: *const u16,
        ) -> i32;
    }
    if hwnd == 0 {
        return;
    }
    let description = if count > 0 {
        format!("{count} threads with new notifications")
    } else {
        String::new()
    };
    let wide: Vec<_> = description.encode_utf16().chain([0]).collect();
    // Both buffers are borrowed synchronously on the window thread.
    let hr = unsafe { coop_taskbar_overlay(hwnd, png.as_mut_ptr(), png.len(), wide.as_ptr()) };
    if hr < 0 {
        tracing::warn!(hr, "Could not update notification badge");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn badge_accepts_canvas_png_and_clears_on_zero_or_null() -> Result<(), &'static str> {
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let (count, icon) = decode(&json!({"count":17,"image":png}))?;
        assert_eq!(count, 17);
        assert!(icon.starts_with(b"\x89PNG"));
        assert!(decode(&json!({"count":0,"image":png}))?.1.is_empty());
        assert!(decode(&json!({"count":1,"image":null}))?.1.is_empty());
        for bad in [
            json!({"count":-1,"image":null}),
            json!({"count":2147483648_u64,"image":null}),
            json!({"count":1.5,"image":null}),
            json!({"count":1}),
            json!({"count":1,"image":"data:image/png;base64,!"}),
            json!({"count":1,"image":format!("data:image/png;base64,{}", "a".repeat(16384))}),
        ] {
            assert!(decode(&bad).is_err());
        }
        Ok(())
    }
}
