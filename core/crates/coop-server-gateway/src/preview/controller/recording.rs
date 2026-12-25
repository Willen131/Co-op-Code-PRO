use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{env, process::Stdio};
use tokio::{process::Child, runtime::Handle, task::JoinHandle};

const LIMIT: u64 = 50 * 1024 * 1024;
pub(super) struct Recording {
    child: Child,
    output: JoinHandle<std::io::Result<Vec<u8>>>,
    next: Instant,
}

impl Recording {
    fn start() -> Result<Self, &'static str> {
        let name = if cfg!(windows) {
            "ffmpeg.exe"
        } else {
            "ffmpeg"
        };
        let exe = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name))
            .find(|p| p.is_file())
            .ok_or("Install FFmpeg to record preview video")?;
        let mut child = coop_process_guard::silent_tokio_command(exe)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "image2pipe",
                "-framerate",
                "10",
                "-vcodec",
                "mjpeg",
                "-i",
                "pipe:0",
                "-an",
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-b:v",
                "2M",
                "-f",
                "webm",
                "pipe:1",
            ])
            .env_clear()
            .envs(
                ["SystemRoot", "WINDIR", "TEMP", "TMP", "TMPDIR"]
                    .into_iter()
                    .filter_map(|k| env::var_os(k).map(|v| (k, v))),
            )
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "Cannot launch FFmpeg")?;
        let stdout = child.stdout.take().ok_or("Cannot read recording")?;
        let output = tokio::spawn(async move {
            let mut bytes = vec![];
            stdout.take(LIMIT + 1).read_to_end(&mut bytes).await?;
            Ok(bytes)
        });
        Ok(Self {
            child,
            output,
            next: Instant::now(),
        })
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), &'static str> {
        let input = self.child.stdin.as_mut().ok_or("Recording ended")?;
        Handle::current()
            .block_on(tokio::time::timeout(
                Duration::from_secs(5),
                input.write_all(bytes),
            ))
            .map_err(|_| "Encoder timed out")?
            .map_err(|_| "Recording failed")?;
        self.next = Instant::now() + Duration::from_millis(100);
        Ok(())
    }
    pub(super) fn finish(mut self) -> Outcome {
        self.child.stdin.take();
        let bytes = Handle::current()
            .block_on(tokio::time::timeout(Duration::from_secs(15), async {
                let ok = self.child.wait().await.ok()?.success();
                let bytes = self.output.await.ok()?.ok()?;
                (ok && bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
                    && bytes.len() <= LIMIT as usize)
                    .then_some(bytes)
            }))
            .ok()
            .flatten()
            .ok_or("Recording failed or exceeded 50 MiB")?;
        let mut result = json!({"createdAt":now()});
        result["data"] = Value::String(STANDARD.encode(bytes));
        Ok(result)
    }
}
impl Controller {
    pub(super) fn record(&mut self) -> Outcome {
        if self.recording.is_some() {
            return Err("Already recording");
        }
        self.recording = Some(Recording::start()?);
        self.record_frame();
        if self.recording.is_none() {
            return Err("Recording unavailable");
        }
        Ok(json!({"recording":true,"startedAt":now()}))
    }
    pub(super) fn record_frame(&mut self) {
        if !self.dialog.is_null()
            || self
                .recording
                .as_ref()
                .is_none_or(|r| r.next > Instant::now())
        {
            return;
        }
        let Some(mut task) = self.recording.take() else {
            return;
        };
        if let Ok(data) = self.call(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":80,"captureBeyondViewport":false}),
        ) && let Some(encoded) = data["data"].as_str()
            && let Ok(bytes) = STANDARD.decode(encoded)
            && task.write(&bytes).is_ok()
        {
            self.recording = Some(task);
        }
    }
}
