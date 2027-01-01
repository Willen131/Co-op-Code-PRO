use coop_provider_core::{frames::Frames, process_env::provider_environment};
use serde_json::Value;
use std::{ffi::OsString, io, time::Duration};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt};

pub(super) fn environment(variables: &[(String, String)]) -> Vec<(OsString, OsString)> {
    let bash = std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH")
        .map(|value| (OsString::from("CLAUDE_CODE_GIT_BASH_PATH"), value));
    provider_environment(
        bash.into_iter()
            .chain(variables.iter().map(|(k, v)| (k.into(), v.into()))),
    )
}

pub(super) async fn next(
    output: &mut (impl AsyncBufRead + Unpin),
    frames: &mut Frames,
) -> io::Result<Option<Value>> {
    loop {
        let buf = output.fill_buf().await?;
        let (used, frame) = frames
            .feed(buf)
            .map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;
        output.consume(used);
        if let Some((frame, _)) = frame {
            return Ok(Some(frame));
        }
        if used == 0 {
            return Ok(None);
        }
    }
}

const TAIL: usize = 8 * 1024;
async fn drain(mut reader: impl AsyncRead + Unpin) -> String {
    let mut bytes = std::collections::VecDeque::with_capacity(TAIL);
    let mut chunk = [0; 2048];
    while let Ok(n @ 1..) = reader.read(&mut chunk).await {
        bytes.drain(..(bytes.len() + n).saturating_sub(TAIL));
        bytes.extend(&chunk[..n]);
    }
    while matches!(bytes.front(), Some(0x80..=0xbf)) {
        bytes.pop_front();
    }
    let tail = String::from_utf8_lossy(bytes.make_contiguous());
    tail[tail.ceil_char_boundary(tail.len().saturating_sub(TAIL))..]
        .trim()
        .to_owned()
}

pub(super) struct Stderr(tokio::task::JoinHandle<String>);
impl Stderr {
    pub fn start(
        reader: tokio::process::ChildStderr,
        variables: &[(String, String)],
        mcp_token: Option<&str>,
    ) -> Self {
        let secrets: Vec<_> = variables
            .iter()
            .filter(|(name, _)| {
                let name = name.to_ascii_uppercase();
                ["KEY", "SECRET", "PASSWORD", "TOKEN", "AUTH"]
                    .iter()
                    .any(|marker| name.contains(marker))
            })
            .map(|(_, value)| value.as_str())
            .chain(mcp_token)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect();
        Self(tokio::spawn(async move {
            let mut tail = drain(reader).await;
            for secret in secrets {
                tail = tail.replace(&secret, "[REDACTED]");
                let start = tail.ceil_char_boundary(tail.len().saturating_sub(TAIL));
                tail.drain(..start);
            }
            tail
        }))
    }
    pub async fn finish(&mut self) -> String {
        tokio::time::timeout(Duration::from_millis(250), &mut self.0)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    }
}
impl Drop for Stderr {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounds_stderr_and_keeps_final_diagnostic() {
        let data = format!("{}root cause", "界".repeat(TAIL));
        let tail = drain(data.as_bytes()).await;
        assert!(tail.len() <= TAIL);
        assert!(!tail.contains('�'));
        assert!(tail.ends_with("root cause"));
    }

    #[tokio::test]
    async fn reads_after_banner_and_at_eof() -> io::Result<()> {
        let mut output = b"warning\n{\"type\":\"result\"}".as_slice();
        let mut frames = Frames::default();
        assert_eq!(
            next(&mut output, &mut frames).await?,
            Some(serde_json::json!({"type":"result"}))
        );
        assert_eq!(next(&mut output, &mut frames).await?, None);
        Ok(())
    }

    #[test]
    fn credentials_are_explicit_and_instance_local() {
        let first = environment(&[("ANTHROPIC_API_KEY".into(), "first".into())]);
        let second = environment(&[]);
        assert!(
            first
                .iter()
                .any(|(k, v)| k == "ANTHROPIC_API_KEY" && v == "first")
        );
        assert!(!second.iter().any(|(k, _)| k == "ANTHROPIC_API_KEY"
            || k == "CLAUDE_CODE_OAUTH_TOKEN"
            || k == "ANTHROPIC_AUTH_TOKEN"));
    }

    #[test]
    fn config_directory_is_scoped_to_the_selected_instance() {
        for dir in ["profile-one", "profile-two"] {
            let vars = environment(&[("CLAUDE_CONFIG_DIR".into(), dir.into())]);
            let configs: Vec<_> = vars
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("CLAUDE_CONFIG_DIR"))
                .map(|(_, v)| v.to_string_lossy())
                .collect();
            assert_eq!(configs, [dir]);
        }
    }
}
