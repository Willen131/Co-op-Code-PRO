//! Cancellation-safe NDJSON framing shared by provider stdout readers.
use serde::de::IgnoredAny;
use serde_json::{Deserializer, Value};

pub const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_NOISE_LINES: usize = 64;
const MAX_SKIPPED_BYTES: usize = 4 * MAX_FRAME;
const RPC_PREFIX_BYTES: usize = 4096;
const OVERSIZED_RPC: &str = "provider JSON-RPC frame exceeds size limit";

// A response can be truncated in the middle of its first value. Inspect only
// top-level keys, skipping complete values so logs quoting RPCs stay noise.
fn rpc_prefix(prefix: &[u8]) -> bool {
    let Some(mut rest) = prefix.trim_ascii_start().strip_prefix(b"{") else {
        return false;
    };
    loop {
        let mut keys = Deserializer::from_slice(rest).into_iter::<String>();
        let Some(Ok(key)) = keys.next() else {
            return false;
        };
        let Some(value) = rest[keys.byte_offset()..]
            .trim_ascii_start()
            .strip_prefix(b":")
        else {
            return false;
        };
        if matches!(
            key.as_str(),
            "jsonrpc" | "id" | "method" | "params" | "result" | "error"
        ) {
            return true;
        }
        let mut values = Deserializer::from_slice(value).into_iter::<IgnoredAny>();
        if !matches!(values.next(), Some(Ok(_))) {
            return false;
        }
        let Some(next) = value[values.byte_offset()..]
            .trim_ascii_start()
            .strip_prefix(b",")
        else {
            return false;
        };
        rest = next;
    }
}

pub type FrameRead = (usize, Option<(Value, usize)>);

#[derive(Default)]
pub struct Frames {
    partial: Vec<u8>,
    length: usize,
    skipped: usize,
    noise: usize,
}

impl Frames {
    /// Pass one fill_buf slice (empty at EOF), then consume exactly the returned count.
    pub fn feed(&mut self, input: &[u8]) -> Result<FrameRead, &'static str> {
        let newline = input.iter().position(|&b| b == b'\n');
        let end = newline.unwrap_or(input.len());
        let used = end + usize::from(newline.is_some());
        let previous = self.length;
        self.length = previous.saturating_add(end);
        if self.length <= MAX_FRAME {
            self.partial.extend_from_slice(&input[..end]);
        } else {
            if previous <= MAX_FRAME {
                // Classify exactly once at overflow, even if one fill_buf
                // contains the entire line or the peer never sends a newline.
                let mut prefix = std::mem::take(&mut self.partial);
                prefix.truncate(RPC_PREFIX_BYTES);
                let take = end.min(RPC_PREFIX_BYTES - prefix.len());
                prefix.extend_from_slice(&input[..take]);
                if rpc_prefix(&prefix) {
                    return Err(OVERSIZED_RPC);
                }
            }
            if self.length.saturating_add(self.skipped) > MAX_SKIPPED_BYTES {
                return Err("provider stdout noise byte budget exceeded");
            }
        }
        if newline.is_none() && !input.is_empty() {
            return Ok((used, None));
        }
        let length = std::mem::take(&mut self.length);
        if input.is_empty() && length == 0 {
            return Ok((0, None));
        }
        let parsed = if length <= MAX_FRAME {
            serde_json::from_slice::<Value>(&self.partial)
                .ok()
                .filter(Value::is_object)
        } else {
            None
        };
        self.partial.clear();
        if self.partial.capacity() > 64 * 1024 {
            self.partial = Vec::new();
        }
        let bytes = length + usize::from(newline.is_some());
        if let Some(frame) = parsed {
            self.noise = 0;
            self.skipped = 0;
            return Ok((used, Some((frame, bytes))));
        }
        self.noise += 1;
        self.skipped += bytes;
        if self.noise > MAX_NOISE_LINES || self.skipped > MAX_SKIPPED_BYTES {
            return Err("provider stdout noise budget exceeded");
        }
        Ok((used, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_rpc_fails_at_overflow_without_waiting_for_a_delimiter() -> Result<(), &'static str>
    {
        let mut bytes = Vec::with_capacity(MAX_FRAME + 4);
        for (key, split) in [
            (r#"{"jsonrpc":"2.0","id":1,"result":""#, 0),
            (r#"  { "id" : 2, "result":""#, 5),
            (r#"{"method":"session/update","params":""#, MAX_FRAME),
            (r#"{"result":""#, 1),
            (r#"{"params":""#, 4),
            (r#"{"meta":[{"t":1}],"err\u006fr":""#, 12),
        ] {
            bytes.clear();
            bytes.extend_from_slice(key.as_bytes());
            bytes.resize(MAX_FRAME + 1, b'x');
            let mut frames = Frames::default();
            if split > 0 {
                assert_eq!(frames.feed(&bytes[..split])?, (split, None));
            }
            assert_eq!(frames.feed(&bytes[split..]), Err(OVERSIZED_RPC), "{key}");
            assert_eq!(frames.partial.capacity(), 0);
        }
        bytes.extend_from_slice(b"\"}\n");
        assert_eq!(Frames::default().feed(&bytes), Err(OVERSIZED_RPC));
        Ok(())
    }

    #[test]
    fn accepts_exact_limit_and_bounds_unterminated_noise() -> Result<(), &'static str> {
        let mut frames = Frames::default();
        let mut record = b"{\"id\":1}".to_vec();
        record.resize(MAX_FRAME, b' ');
        assert_eq!(frames.feed(&record)?, (MAX_FRAME, None));
        assert_eq!(
            frames.feed(b"\n")?,
            (1, Some((serde_json::json!({"id":1}), MAX_FRAME + 1)))
        );
        record.fill(b'x');
        for _ in 0..MAX_SKIPPED_BYTES / MAX_FRAME {
            assert_eq!(frames.feed(&record)?, (MAX_FRAME, None));
        }
        assert_eq!(
            frames.feed(b"x"),
            Err("provider stdout noise byte budget exceeded")
        );
        Ok(())
    }

    #[test]
    fn oversized_log_ignores_nested_rpc_and_resumes_at_next_line() -> Result<(), &'static str> {
        let mut frames = Frames::default();
        let mut log = br#"{"detail":{"id":1},"text":"\"method\": "#.to_vec();
        log.resize(MAX_FRAME + 1, b'x');
        assert_eq!(frames.feed(&log)?, (log.len(), None));
        assert_eq!(frames.partial.capacity(), 0);
        assert_eq!(frames.feed(b"{}\n{\"id\":1}\n")?, (3, None));
        assert_eq!(
            frames.feed(b"{\"id\":1}\n")?,
            (9, Some((serde_json::json!({"id":1}), 9)))
        );
        Ok(())
    }

    #[test]
    fn discards_whole_oversized_record_then_accepts_unterminated_json() -> Result<(), &'static str>
    {
        let mut frames = Frames::default();
        for part in [
            b"banner\n".as_slice(),
            b"\xff\n",
            b"{bad}\n",
            &vec![b' '; MAX_FRAME],
            b"{}\n",
        ] {
            assert_eq!(frames.feed(part)?, (part.len(), None));
        }
        assert_eq!(frames.feed(b"{\"a\":")?, (5, None));
        assert_eq!(frames.feed(b"1}")?, (2, None));
        assert_eq!(
            frames.feed(b"")?,
            (0, Some((serde_json::json!({"a":1}), 7)))
        );
        assert_eq!(frames.feed(b"")?, (0, None));
        Ok(())
    }

    #[test]
    fn noise_is_bounded_and_resets_after_a_good_record() -> Result<(), &'static str> {
        let mut frames = Frames::default();
        for _ in 0..MAX_NOISE_LINES {
            frames.feed(b"\n")?;
        }
        assert_eq!(
            frames.feed(b"{}\r\nmore")?,
            (4, Some((serde_json::json!({}), 4)))
        );
        for _ in 0..MAX_NOISE_LINES {
            frames.feed(b"oops\n")?;
        }
        assert!(frames.feed(b"oops\n").is_err());
        Ok(())
    }
}
