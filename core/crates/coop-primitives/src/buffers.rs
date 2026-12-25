//! @layer L0
//! @purpose Transport-safe UTF-8 text truncation and redacted constant-time secret byte buffers
//! @invariants Zero I/O; truncation is UTF-8 char-boundary safe and idempotent; SecretBytes never leaks via Debug/Display
//! @public-surface TRUNCATION_MARKER, truncate_for_transport, BoundedText, SecretBytes

use std::fmt;

use bytes::Bytes;
use serde::{Deserialize, Serialize};

/// Exact marker matching `WireProjection.ts:31` (35 UTF-8 bytes).
pub const TRUNCATION_MARKER: &str = "\n… output truncated for transport";

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Exact port of `WireProjection.ts:27-53`.
/// Ensures the returned string is at most `max_utf8_bytes` UTF-8 bytes, includes
/// `TRUNCATION_MARKER` inside that budget when truncated, is UTF-8 char-boundary safe,
/// strips trailing U+FFFD replacement characters before the marker, and is idempotent.
pub fn truncate_for_transport(input: &str, max_utf8_bytes: usize) -> (String, bool) {
    if input.len() <= max_utf8_bytes {
        return (input.to_owned(), false);
    }
    let marker_len = TRUNCATION_MARKER.len();
    if max_utf8_bytes < marker_len {
        let end = floor_char_boundary(TRUNCATION_MARKER, max_utf8_bytes);
        return (TRUNCATION_MARKER[..end].to_owned(), true);
    }
    let budget = max_utf8_bytes - marker_len;
    let end = floor_char_boundary(input, budget);
    let prefix = input[..end].trim_end_matches('\u{FFFD}');
    let mut out = String::with_capacity(prefix.len() + marker_len);
    out.push_str(prefix);
    out.push_str(TRUNCATION_MARKER);
    (out, true)
}

/// Transport-bounded text value created via `truncate_for_transport`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BoundedText {
    text: String,
    truncated: bool,
}

impl BoundedText {
    pub fn new(input: &str, max_utf8_bytes: usize) -> Self {
        let (text, truncated) = truncate_for_transport(input, max_utf8_bytes);
        Self { text, truncated }
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub const fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn into_inner(self) -> String {
        self.text
    }
}

impl AsRef<str> for BoundedText {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for BoundedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// Opaque secret bytes wrapper that redacts `Debug`/`Display` and uses constant-time equality.
#[derive(Clone)]
pub struct SecretBytes(Bytes);

impl SecretBytes {
    pub fn new(bytes: impl Into<Bytes>) -> Self {
        Self(bytes.into())
    }

    pub fn from_slice(slice: &[u8]) -> Self {
        Self(Bytes::copy_from_slice(slice))
    }

    pub fn expose_secret(&self) -> &[u8] {
        self.0.as_ref()
    }

    pub fn as_bytes(&self) -> &Bytes {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn ct_eq(&self, other: &Self) -> bool {
        let a = self.0.as_ref();
        let b = other.0.as_ref();
        let max_len = a.len().max(b.len());
        let mut diff: u8 = u8::from(a.len() != b.len());
        for i in 0..max_len {
            let ba = a.get(i).copied().unwrap_or(0);
            let bb = b.get(i).copied().unwrap_or(0);
            diff |= ba ^ bb;
        }
        std::hint::black_box(diff) == 0
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl PartialEq for SecretBytes {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other)
    }
}

impl Eq for SecretBytes {}

impl From<Bytes> for SecretBytes {
    fn from(value: Bytes) -> Self {
        Self(value)
    }
}

impl From<Vec<u8>> for SecretBytes {
    fn from(value: Vec<u8>) -> Self {
        Self(Bytes::from(value))
    }
}

impl From<&[u8]> for SecretBytes {
    fn from(value: &[u8]) -> Self {
        Self::from_slice(value)
    }
}

impl From<String> for SecretBytes {
    fn from(value: String) -> Self {
        Self(Bytes::from(value))
    }
}

#[cfg(test)]
mod tests {
    use super::{BoundedText, SecretBytes, TRUNCATION_MARKER, truncate_for_transport};

    #[test]
    fn truncate_for_transport_preserves_short_text_and_is_idempotent() {
        let short = "hello world";
        assert_eq!(truncate_for_transport(short, 64), (short.to_owned(), false));

        let long = "a".repeat(200);
        let (first, truncated) = truncate_for_transport(&long, 80);
        assert!(truncated);
        assert!(first.len() <= 80);
        assert!(first.ends_with(TRUNCATION_MARKER));
        let (second, truncated_again) = truncate_for_transport(&first, 80);
        assert!(!truncated_again);
        assert_eq!(second, first);
    }

    #[test]
    fn truncate_for_transport_respects_utf8_boundaries_and_strips_fffd() {
        // Each CJK char is 3 bytes; each emoji is 4 bytes.
        let multibyte = "你好世界🚀🎉✨测试文本".repeat(5);
        for cap in [0, 1, 2, 3, 10, 34, 35, 36, 37, 38, 39, 40, 41, 50, 64] {
            let (out, truncated) = truncate_for_transport(&multibyte, cap);
            assert!(truncated);
            assert!(out.len() <= cap, "cap={cap} exceeded by {}", out.len());
            assert_eq!(truncate_for_transport(&out, cap), (out.clone(), false));
        }

        let with_fffd = format!("abc\u{FFFD}\u{FFFD}{}", "z".repeat(100));
        let cap = 3 + 6 + TRUNCATION_MARKER.len();
        let (out, truncated) = truncate_for_transport(&with_fffd, cap);
        assert!(truncated);
        assert_eq!(out, format!("abc{TRUNCATION_MARKER}"));

        let bounded = BoundedText::new("hello world", 5);
        assert!(bounded.is_truncated());
        assert!(bounded.as_str().len() <= 5);
    }

    #[test]
    fn secret_bytes_redacts_formatting_and_compares_constant_time() {
        let a = SecretBytes::from_slice(b"super-secret-token");
        let b = SecretBytes::from(b"super-secret-token".to_vec());
        let c = SecretBytes::from_slice(b"super-secret-tokeN");
        let d = SecretBytes::from_slice(b"short");

        assert_eq!(format!("{a:?}"), "[REDACTED]");
        assert_eq!(format!("{a}"), "[REDACTED]");
        assert!(!format!("{a:?}").contains("super-secret"));
        assert_eq!(a, b);
        assert!(a.ct_eq(&b));
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.expose_secret(), b"super-secret-token");
        assert_eq!(a.len(), 18);
        assert!(!a.is_empty());
    }
}
