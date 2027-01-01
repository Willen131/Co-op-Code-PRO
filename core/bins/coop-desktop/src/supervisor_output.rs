//! Bounded stdout/stderr capture for a single guarded server generation.
//! No untrusted output enters tracing or the diagnostic ring before redaction.

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, BufReader};
use tokio::sync::mpsc;

use super::{ControlPipeMessage, SERVER_OUTPUT_RING_BYTES, parse_fd5_control_line};

// Control records are small NDJSON objects. Discard whole oversized records rather
// than interpreting a suffix of a log line as a fresh control message.
pub(super) const MAX_PIPE_LINE_BYTES: usize = 64 * 1024;

pub(super) struct PipeLines<R> {
    reader: BufReader<R>,
    bytes: Vec<u8>,
    overflow: bool,
}

impl<R: AsyncRead + Unpin> PipeLines<R> {
    pub(super) fn new(reader: R) -> Self {
        Self { reader: BufReader::new(reader), bytes: Vec::new(), overflow: false }
    }

    pub(super) async fn next_line(&mut self) -> io::Result<Option<String>> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                if self.bytes.is_empty() && !self.overflow {
                    return Ok(None);
                }
                break;
            }
            let end = chunk.iter().position(|&byte| byte == b'\n');
            let len = end.unwrap_or(chunk.len());
            if len > MAX_PIPE_LINE_BYTES - self.bytes.len() {
                self.overflow = true;
            } else if !self.overflow {
                self.bytes.extend_from_slice(&chunk[..len]);
            }
            self.reader.consume(len + usize::from(end.is_some()));
            if end.is_some() {
                break;
            }
        }
        let line = if std::mem::take(&mut self.overflow) {
            String::from("[oversized server output record omitted]")
        } else {
            let bytes = self.bytes.strip_suffix(b"\r").unwrap_or(&self.bytes);
            String::from_utf8_lossy(bytes).into_owned()
        };
        self.bytes.clear();
        Ok(Some(line))
    }
}

#[derive(Default, Clone)]
pub struct ServerOutputRing {
    inner: Arc<Mutex<VecDeque<u8>>>,
    credentials: Arc<[String]>,
}

impl std::fmt::Debug for ServerOutputRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerOutputRing").field("bytes", &self.inner.lock().len()).finish()
    }
}

impl ServerOutputRing {
    pub(super) fn for_generation(secret: &str, token: &str, external: Option<String>) -> Self {
        let mut credentials = vec![secret.to_owned(), token.to_owned()];
        if let Some(value) = external {
            // The pipe is line-oriented. Match independently printed fragments too.
            credentials.extend(value.lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned));
        }
        Self {
            credentials: credentials.into(),
            ..Self::default()
        }
    }

    fn sensitive(&self, line: &str, stage: bool) -> bool {
        // Do not try to reconstruct a credential's boundary across JSON escaping,
        // quoting, multiline encodings, or command-line switches.
        let lower = line.to_ascii_lowercase();
        // Stage names can legitimately identify a subsystem such as secrets.open.
        // Check secret fields there, while keeping broad filtering for raw logs.
        let secret_field = if stage {
            lower.split(['.', '-', '_']).any(|part| part.ends_with("secret"))
        } else {
            lower.contains("secret")
        };
        self.credentials.iter().any(|value| line.contains(value))
            || secret_field
            || [
                "authorization", "bearer ", "cookie", "token", "password", "passwd",
                "api_key", "api-key", "apikey", "private key", "access_key", "credential",
                "sk-", "ghp_", "github_pat_", "x-auth", "signature=",
            ].iter().any(|marker| lower.contains(*marker))
            || (line.contains("://") && line.contains('@'))
            || line.split(|c: char| !c.is_ascii_hexdigit()).any(|part| part.len() >= 64)
    }

    fn sanitize<'a>(&self, line: &'a str) -> &'a str {
        if self.sensitive(line, false) {
            "[sensitive server output redacted]"
        } else {
            line
        }
    }

    pub fn push_line(&self, line: &str) {
        self.append(self.sanitize(line));
    }

    fn append(&self, line: &str) {
        let start = line.len().saturating_sub(SERVER_OUTPUT_RING_BYTES - 1);
        let tail = &line.as_bytes()[start..];
        let mut guard = self.inner.lock();
        let discard = (guard.len() + tail.len() + 1).saturating_sub(SERVER_OUTPUT_RING_BYTES);
        guard.drain(..discard);
        guard.extend(tail);
        guard.push_back(b'\n');
        while guard.front().is_some_and(|byte| byte & 0xc0 == 0x80) {
            guard.pop_front();
        }
    }

    pub fn snapshot(&self) -> String {
        let bytes: Vec<u8> = self.inner.lock().iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub(super) async fn drain(
        self,
        input: impl AsyncRead + Unpin,
        mut control: Option<mpsc::Sender<ControlPipeMessage>>,
    ) {
        let stdout = control.is_some();
        let mut lines = PipeLines::new(input);
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(err) => {
                    self.push_line(&format!("server output read failed: {err}"));
                    tracing::warn!(stdout, %err, "server output read failed");
                    break;
                }
            };
            if stdout && let Ok(mut frame) = parse_fd5_control_line(&line) {
                // Check the decoded value, since JSON escapes can obscure a credential.
                // Never turn an invalid stage into a valid lease renewal by redacting it.
                if let ControlPipeMessage::StartupProgress { stage, .. } = &mut frame {
                    if !super::valid_stage(stage) {
                        continue;
                    }
                    if self.sensitive(stage, true) {
                        *stage = "redacted".into();
                    }
                }
                match frame {
                    ControlPipeMessage::StartupProgress { .. } | ControlPipeMessage::ServerReady { .. } => {
                        let ready = matches!(frame, ControlPipeMessage::ServerReady { .. });
                        if let Some(tx) = control.as_ref()
                            && (tx.send(frame).await.is_err() || ready)
                        {
                            control = None;
                        }
                        continue;
                    }
                    ControlPipeMessage::Unknown => {}
                    _ => continue,
                }
            }
            let safe = self.sanitize(&line);
            self.append(safe);
            if stdout {
                tracing::debug!(target: "coop_server::stdout", "{safe}");
            } else {
                tracing::info!(target: "coop_server::stderr", "{safe}");
            }
        }
    }
}
