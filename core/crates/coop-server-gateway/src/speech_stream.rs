//! Whisper publishes replaceable text between stable window boundaries.
use super::*;
pub(in crate::ws_voice) fn append_segment(out: &mut String, text: &str) {
    let text = text.trim();
    if !out.is_empty() && !text.is_empty() {
        out.push(' ');
    }
    out.push_str(text);
}

const RATE: usize = coop_ffi_speech::pcm::SAMPLE_RATE_HZ as usize;
const PREVIEW_STEP: usize = 4 * RATE;
const WINDOW: usize = 16 * RATE;

// Whisper decodes independent windows. Prefer a quiet 100 ms interval and retain
// at least one second after the cut, so a partial final word stays tentative.
fn boundary(samples: &[f32]) -> usize {
    const FRAME: usize = RATE / 10;
    let end = WINDOW - RATE;
    let start = end - 3 * RATE;
    samples[start..end]
        .as_chunks::<FRAME>().0.iter()
        .enumerate()
        .map(|(i, frame)| {
            (
                start + i * FRAME + FRAME / 2,
                frame.iter().map(|s| s * s).sum::<f32>(),
            )
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .filter(|(_, score)| *score < FRAME as f32 * 0.0001)
        .map_or(end, |(at, _)| at)
}

impl super::super::Recording {
    pub(in crate::ws_voice) async fn preview(&mut self) -> Result<Value, GatewayError> {
        let stable = self.samples.len() >= WINDOW;
        if !stable && self.received - self.last_decode < PREVIEW_STEP {
            return Ok(Value::Null);
        }
        let session = self
            .session
            .take()
            .ok_or_else(|| bad("Speech stream has not started."))?;
        let samples = std::mem::take(&mut self.samples);
        let (session, samples, result) = blocking(move || {
            let end = if stable {
                boundary(&samples)
            } else {
                samples.len()
            };
            let pcm = BorrowedPcm16kMono::new(&samples[..end]).map_err(|_| bad("invalid_audio"))?;
            let result = session.decode(pcm, stable)?;
            let mut samples = samples;
            if stable {
                samples.drain(..end);
            }
            Ok((session, samples, result))
        })
        .await?;
        self.session = Some(session);
        self.samples = samples;
        self.last_decode = self.received;
        let tentative = if stable {
            append_segment(&mut self.committed, &result);
            String::new()
        } else if self.committed.is_empty() || result.is_empty() {
            result
        } else {
            format!(" {result}")
        };
        Ok(json!({"committed":self.committed,"tentative":tentative}))
    }
}
