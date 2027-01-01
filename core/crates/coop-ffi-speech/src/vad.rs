use crate::{
    SpeechError,
    lifecycle::SpeechHandle,
    native::Vad,
    pcm::{BorrowedPcm16kMono, SAMPLE_RATE_HZ},
    vad_contract::*,
};
use parking_lot::Mutex;
use std::{ops::Range, path::Path};

const RATE: usize = SAMPLE_RATE_HZ as usize;

pub struct SileroVad(SpeechHandle<Mutex<Vad>>);

impl SileroVad {
    pub fn load(path: &Path) -> Result<Self, SpeechError> {
        Ok(Self(SpeechHandle::load(|generation| {
            Vad::load(path, generation).map(Mutex::new)
        })?))
    }

    pub fn generation(&self) -> u64 {
        self.0.generation()
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }

    pub fn unload(self) {
        self.0.cancel_join_unload();
    }

    pub fn recording(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        streaming: bool,
    ) -> Result<Segmenter, SpeechError> {
        let lease = self.0.lease(self.0.generation())?;
        let mut vad = lease.handle()?.lock();
        vad.reset()?;
        let mut segments = Segmenter::new(streaming);
        let (frames, tail) = pcm.samples().as_chunks::<FRAME_SAMPLES>();
        for frame in frames {
            segments.push(vad.score(BorrowedPcm16kMono::new(frame)?)?);
        }
        if !tail.is_empty() {
            let mut frame = [0.; FRAME_SAMPLES];
            frame[..tail.len()].copy_from_slice(tail);
            segments.push(vad.score(BorrowedPcm16kMono::new(&frame)?)?);
        }
        Ok(segments)
    }

    /// Scores `pcm` and returns speech sample ranges after applying silence filtering.
    pub fn filter_ranges(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        streaming: bool,
    ) -> Result<Vec<Range<usize>>, SpeechError> {
        let mut seg = self.recording(pcm, streaming)?;
        Ok(seg.take_filtered(pcm.samples().len(), true))
    }

    /// Scores `pcm` and returns concatenated speech-only samples (empty if all silence).
    pub fn filter_pcm(
        &self,
        pcm: BorrowedPcm16kMono<'_>,
        streaming: bool,
    ) -> Result<Vec<f32>, SpeechError> {
        let ranges = self.filter_ranges(pcm, streaming)?;
        let total: usize = ranges.iter().map(Range::len).sum();
        let src = pcm.samples();
        let mut filtered = Vec::with_capacity(total);
        for range in ranges {
            filtered.extend_from_slice(&src[range]);
        }
        Ok(filtered)
    }
}

pub struct Segmenter {
    scores: Vec<VadProbability>,
    keep: Vec<bool>,
    onset: usize,
    remaining: Option<usize>,
    tail: usize,
    cursor: usize,
}

impl Segmenter {
    pub fn new(streaming: bool) -> Self {
        Self {
            scores: Vec::new(),
            keep: Vec::new(),
            onset: 0,
            remaining: None,
            tail: if streaming {
                STREAMING_POST_ROLL_FRAMES
            } else {
                OFFLINE_POST_ROLL_FRAMES
            },
            cursor: 0,
        }
    }

    fn prefill(&mut self) {
        let from = self.keep.len().saturating_sub(PRE_ROLL_FRAMES + 1);
        self.keep[from..].fill(true);
    }

    pub fn push(&mut self, p: VadProbability) {
        let i = self.keep.len();
        self.scores.push(p);
        self.keep.push(false);
        if p.filter_speech() {
            if self.remaining.is_none() {
                self.onset += 1;
                if self.onset < FILTER_START_FRAMES {
                    return;
                }
                self.onset = 0;
                self.prefill();
            }
            self.remaining = Some(self.tail);
            self.keep[i] = true;
        } else {
            self.onset = 0;
            self.remaining = self.remaining.and_then(|n| n.checked_sub(1));
            self.keep[i] = self.remaining.is_some();
        }
    }

    /// Returns sample ranges in the original recording. A stream may still
    /// need the quiet suffix when a later onset confirms.
    pub fn take_filtered(&mut self, samples: usize, finished: bool) -> Vec<Range<usize>> {
        let end = samples.min(self.keep.len() * FRAME_SAMPLES);
        if finished && self.onset > 0 {
            self.prefill();
        }
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for i in self.cursor / FRAME_SAMPLES..end.div_ceil(FRAME_SAMPLES) {
            if !self.keep[i] {
                continue;
            }
            let start = self.cursor.max(i * FRAME_SAMPLES);
            let to = end.min((i + 1) * FRAME_SAMPLES);
            if start >= to {
                continue;
            }
            if let Some(last) = ranges.last_mut().filter(|r| r.end == start) {
                last.end = to;
            } else {
                ranges.push(start..to);
            }
            self.cursor = to;
        }
        self.cursor = self
            .cursor
            .max(end.saturating_sub(PRE_ROLL_FRAMES * FRAME_SAMPLES));
        ranges
    }

    fn pauses(&self, samples: usize, finished: bool) -> Vec<(usize, f64)> {
        let mut speech = None;
        let mut silence = None;
        let mut segments = Vec::new();
        for (i, p) in self.scores.iter().enumerate() {
            let at = i * FRAME_SAMPLES;
            if at >= samples {
                break;
            }
            if p.offline_start() {
                silence = None;
                speech.get_or_insert(at);
            } else if p.offline_silence()
                && let Some(start) = speech
            {
                let gap = *silence.get_or_insert(at);
                if at - gap >= OFFLINE_MIN_SILENCE_MS * RATE / 1000 {
                    if gap - start > OFFLINE_MIN_SPEECH_MS_EXCLUSIVE * RATE / 1000 {
                        segments.push(start..gap);
                    }
                    speech = None;
                    silence = None;
                }
            }
        }
        if let Some(start) = speech
            && samples - start > OFFLINE_MIN_SPEECH_MS_EXCLUSIVE * RATE / 1000
        {
            segments.push(start..samples);
        }
        let mut end = 0;
        let mut gaps = Vec::new();
        for segment in segments {
            if segment.start > end {
                gaps.push((
                    (end + segment.start) / 2,
                    (segment.start - end) as f64 / RATE as f64,
                ));
            }
            end = segment.end;
        }
        if finished && samples > end {
            gaps.push(((end + samples) / 2, (samples - end) as f64 / RATE as f64));
        }
        gaps
    }

    /// Use on offline models without long-form support. Like take_filtered,
    /// this advances the read cursor; choose one mode per recording.
    pub fn take_offline(
        &mut self,
        samples: usize,
        max_audio_ms: usize,
        finished: bool,
    ) -> Vec<Range<usize>> {
        let end = samples.min(self.scores.len() * FRAME_SAMPLES);
        let max = if max_audio_ms == 0 {
            40 * RATE
        } else {
            (max_audio_ms.min(80000) * RATE / 2000).max(1)
        };
        let min = (max / 4).min(5 * RATE);
        let target = (max as f64 * 0.75).min(30. * RATE as f64);
        let ahead = if finished {
            0
        } else {
            min.max((PRE_ROLL_FRAMES + FILTER_START_FRAMES) * FRAME_SAMPLES)
        };
        let mut chunks = Vec::new();
        if end > self.cursor + max + ahead {
            let gaps = self.pauses(end, finished);
            while end > self.cursor + max + ahead {
                let mut best = None;
                let mut fallback = None;
                for &(cut, gap) in &gaps {
                    if cut <= self.cursor {
                        continue;
                    }
                    let pos = cut - self.cursor;
                    if !(min..=max).contains(&pos) {
                        continue;
                    }
                    let off = (pos as f64 - target) / RATE as f64;
                    let score = gap.min(1.) - off.abs() * if off > 0. { 0.1 } else { 0.05 };
                    if fallback.is_none_or(|(_, s)| score > s) {
                        fallback = Some((cut, score));
                    }
                    if end - cut >= min && best.is_none_or(|(_, s)| score > s) {
                        best = Some((cut, score));
                    }
                }
                let left = end - self.cursor;
                let hard = self.cursor + if left < max + min { left / 2 } else { max };
                let cut = best.or(fallback).map_or(hard, |(at, _)| at);
                chunks.push(self.cursor..cut);
                self.cursor = cut;
            }
        }
        if finished && self.cursor < end {
            chunks.push(self.cursor..end);
            self.cursor = end;
        }
        chunks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frames(seg: &mut Segmenter, p: f32, n: usize) -> Result<(), SpeechError> {
        let prob = VadProbability::new(p)?;
        for _ in 0..n {
            seg.push(prob);
        }
        Ok(())
    }

    #[test]
    fn filter_confirms_onset_keeps_tail_and_preserves_final_syllable() -> Result<(), SpeechError> {
        for (streaming, tail) in [(true, 52), (false, 15)] {
            let mut seg = Segmenter::new(streaming);
            frames(&mut seg, 0.3, 20)?;
            frames(&mut seg, 0.31, 1)?;
            assert!(seg.take_filtered(21 * 512, false).is_empty());
            frames(&mut seg, 0.31, 1)?;
            frames(&mut seg, 0.3, tail + 1)?;
            assert_eq!(
                seg.take_filtered((23 + tail) * 512, false),
                vec![6 * 512..(22 + tail) * 512]
            );
            frames(&mut seg, 0., 20)?;
            frames(&mut seg, 0.31, 1)?;
            let end = (44 + tail) * 512 - 1;
            assert_eq!(seg.take_filtered(end, true), vec![(28 + tail) * 512..end]);
        }
        Ok(())
    }

    #[test]
    fn offline_prefers_pause_near_target_over_short_glitch_and_respects_lookahead()
    -> Result<(), SpeechError> {
        let mut seg = Segmenter::new(false);
        frames(&mut seg, 0.5, 900)?;
        frames(&mut seg, 0.349, 10)?;
        frames(&mut seg, 0.5, 30)?;
        frames(&mut seg, 0.349, 4)?;
        frames(&mut seg, 0.5, 356)?;
        assert!(seg.take_offline(1300 * 512, 0, false).is_empty());
        assert_eq!(
            seg.take_offline(1300 * 512, 0, true),
            [0..905 * 512, 905 * 512..1300 * 512]
        );
        let mut continuous = Segmenter::new(false);
        frames(&mut continuous, 0.6, 1000)?;
        assert_eq!(
            continuous.take_offline(512000, 60000, true),
            [0..256000, 256000..512000]
        );
        Ok(())
    }
}
