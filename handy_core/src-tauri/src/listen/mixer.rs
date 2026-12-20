// Aligns, level-balances and sums the dual capture tracks (microphone +
// process loopback) into ONE 16 kHz mono stream so the downstream pipeline
// transcribes a single audio stream instead of two independent ones competing
// for the serial ASR engine (the reported 10 s+ caption lag).
//
// The mixer is a pure, synchronous struct (like `TrackSegmenter`) so its
// timeline rules stay unit-testable; the async pump wiring lives in
// `session.rs`. It never uses arrival time as an audio timestamp and never
// rewrites sample order: every chunk carries a session-relative
// `capture_start_ms` and the jitter buffer is keyed on that shared timeline.

use std::sync::mpsc::SyncSender;
use std::time::Duration;

use crate::adapters::AudioChunk;
use crate::audio_toolkit::audio::{FrameResampler, TrackId};
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;

/// Working sample rate of the mixed stream (matches the pipeline).
const MIX_SAMPLE_RATE: u32 = WHISPER_SAMPLE_RATE;
/// Resampler output framing (the same 30 ms frame the segmenter consumes).
const RESAMPLER_FRAME_DURATION: Duration = Duration::from_millis(30);
/// Mixed output chunk size: ~100 ms keeps the pipeline fed evenly.
const OUTPUT_CHUNK_SAMPLES: usize = MIX_SAMPLE_RATE as usize / 10;
/// Timeline grace before a lagging live track is declared stalled and its
/// missing span is padded with silence (FR2: 100–200 ms), so bursty delivery
/// cannot clip a word onset.
const STALL_GRACE_SAMPLES: u64 = (MIX_SAMPLE_RATE as usize * 200 / 1000) as u64;
/// A capture stamp this far ahead of a track's expected input position is a
/// real gap (the device delivered nothing): drop the stale buffer and
/// re-anchor instead of feeding minutes of silence through the resampler.
const GAP_RE_ANCHOR_MS: f64 = 250.0;
/// Per-track buffer depth cap (~400 ms). A track buffering more than this
/// ahead of the cursor is trimmed so one side's backlog can never grow
/// without bound.
const MAX_TRACK_DEPTH_SAMPLES: usize = (MIX_SAMPLE_RATE as usize * 400 / 1000) as usize;

/// Sliding RMS normalization target (~ -26 dBFS): every track is driven
/// toward this level so one loud side cannot mask the other (FR3).
const TARGET_RMS: f32 = 0.05;
/// +10 dB boost cap (FR3).
const MAX_GAIN: f32 = 3.162;
/// -20 dB attenuation cap: keeps a very loud track from being crushed.
const MIN_GAIN: f32 = 0.1;
/// Below this RMS a track sits at the noise floor and its gain is held (AGC
/// hold) so silence is never amplified into a permanent VAD speech state.
const NOISE_FLOOR_RMS: f32 = 0.005;
/// Gain time constant (~1 s attack/release) so levels never pump.
const GAIN_TAU_SECS: f32 = 1.0;
/// Tap channel depth (~0.8 s of mixed spans): enough slack for a briefly
/// busy consumer without an unbounded queue.
pub(crate) const TAP_CHANNEL_FRAMES: usize = 8;

/// Session-relative milliseconds to a working-rate sample index.
pub(crate) fn ms_to_sample(ms: u64) -> u64 {
    ms * MIX_SAMPLE_RATE as u64 / 1000
}

/// Working-rate sample index back to session-relative milliseconds.
pub(crate) fn sample_to_ms(sample: u64) -> u64 {
    sample * 1000 / MIX_SAMPLE_RATE as u64
}

/// Average interleaved PCM down to mono (a ragged trailing partial frame is
/// dropped). Mirrors the pipeline's own downmix, which is private to
/// `external_session`.
pub(crate) fn to_mono(pcm: &[f32], channels: u16) -> Vec<f32> {
    if channels <= 1 {
        return pcm.to_vec();
    }
    let channels = channels as usize;
    pcm.chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

/// Map a capture track to its fixed mixer slot.
fn slot(track: TrackId) -> Option<usize> {
    match track {
        TrackId::Mic => Some(0),
        TrackId::Loopback => Some(1),
        // `Mixed` is the mixer's output, never a mixed input.
        TrackId::Mixed => None,
    }
}

/// One capture track's input pipeline: mono downmix, resample to the working
/// rate, a sliding RMS estimate, an AGC gain, and a jitter buffer of working-
/// rate samples keyed on the session timeline.
struct TrackMixState {
    resampler: Option<(u32, FrameResampler)>,
    /// Buffered working-rate samples; `base_sample` is the session-relative
    /// sample index of `buf[0]`.
    buf: Vec<f32>,
    base_sample: u64,
    anchored: bool,
    /// Session-relative stamp of this track's first live frame: the startup
    /// calibration against the shared session clock (FR2).
    origin_ms: Option<u64>,
    /// Session-relative stamp of the next expected input sample; a larger
    /// jump means the device delivered nothing and the gap must be padded.
    next_input_ms: f64,
    /// RMS of the most recent ingested block (sliding level estimate).
    level: f32,
    gain: f32,
    /// Chunks dropped because they arrived behind the output cursor.
    late_dropped: u64,
    /// Times this track's buffer was re-anchored (stale samples dropped).
    reanchored: u64,
    /// Diagnostics: working-rate samples of silence padded in for this track
    /// because it lagged beyond the stall grace window.
    stall_padded: u64,
    /// Diagnostics: total capture gap (ms) bridged with digital silence in
    /// `ingest` (gaps below the re-anchor threshold).
    gap_filled_ms: f64,
    ended: bool,
}

impl TrackMixState {
    fn new() -> Self {
        Self {
            resampler: None,
            buf: Vec::new(),
            base_sample: 0,
            anchored: false,
            origin_ms: None,
            next_input_ms: 0.0,
            level: 0.0,
            gain: 1.0,
            late_dropped: 0,
            reanchored: 0,
            stall_padded: 0,
            gap_filled_ms: 0.0,
            ended: false,
        }
    }

    fn buf_end(&self) -> u64 {
        self.base_sample + self.buf.len() as u64
    }

    fn active(&self) -> bool {
        !self.ended
    }

    /// Ingest one raw capture chunk. `cursor` is the current output cursor in
    /// working-rate samples; nothing at or below it is ever buffered.
    fn ingest(&mut self, chunk: &AudioChunk, cursor: u64) {
        if chunk.pcm_data.is_empty() || chunk.sample_rate == 0 || chunk.channels == 0 {
            return;
        }
        if self.origin_ms.is_none() {
            self.origin_ms = Some(chunk.capture_start_ms);
        }

        let mono = to_mono(&chunk.pcm_data, chunk.channels);
        // Build the resampler from the real device rate, rebuilding (and
        // re-anchoring) on a mid-stream rate change.
        if self
            .resampler
            .as_ref()
            .map_or(true, |(rate, _)| *rate != chunk.sample_rate)
        {
            self.resampler = Some((
                chunk.sample_rate,
                FrameResampler::new(
                    chunk.sample_rate as usize,
                    MIX_SAMPLE_RATE as usize,
                    RESAMPLER_FRAME_DURATION,
                ),
            ));
            self.buf.clear();
            self.anchored = false;
        }

        let start_ms = chunk.capture_start_ms as f64;
        let mut resampled = Vec::new();
        if let Some((rate, rs)) = self.resampler.as_mut() {
            let rate = *rate;
            if !self.anchored {
                // First live frame: anchor the track on the shared session
                // timeline (FR2 startup calibration). Every later resampled
                // sample appends contiguously from here, so the resampler's
                // frame buffering never shifts the alignment.
                self.buf.clear();
                self.base_sample = ms_to_sample(chunk.capture_start_ms);
                self.anchored = true;
            } else {
                let gap_ms = start_ms - self.next_input_ms;
                if gap_ms > GAP_RE_ANCHOR_MS {
                    // Real device hole: drop the stale buffer and re-anchor
                    // on the new stamp instead of feeding a long silence run.
                    if !self.buf.is_empty() {
                        self.reanchored += 1;
                    }
                    self.buf.clear();
                    self.base_sample = ms_to_sample(chunk.capture_start_ms);
                    rs.reset();
                } else if gap_ms > 0.0 {
                    // The device delivered nothing for a moment (WASAPI
                    // loopback is silent between packets): feed digital
                    // silence so later samples keep their capture stamps.
                    let zeros = vec![0.0f32; (gap_ms * rate as f64 / 1000.0).round() as usize];
                    rs.push(&zeros, |s| resampled.extend_from_slice(s));
                    self.gap_filled_ms += gap_ms;
                }
            }
            rs.push(&mono, |s| resampled.extend_from_slice(s));
        }
        self.next_input_ms = start_ms + mono.len() as f64 * 1000.0 / chunk.sample_rate as f64;

        self.update_level(&resampled);
        if resampled.is_empty() {
            return;
        }

        // Audio whose whole span is already behind the cursor is dropped,
        // never mixed retroactively.
        if self.buf_end() + resampled.len() as u64 <= cursor {
            self.late_dropped += 1;
            self.buf.clear();
            self.base_sample = self.base_sample.max(cursor);
            return;
        }

        self.buf.extend_from_slice(&resampled);
        self.trim_below(cursor);
    }

    /// Sliding level estimate: RMS of the newest resampled block.
    fn update_level(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let mean_sq = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
        self.level = mean_sq.max(0.0).sqrt();
    }

    /// Drop everything below the output cursor; it has already been emitted.
    fn trim_below(&mut self, cursor: u64) {
        if cursor <= self.base_sample {
            return;
        }
        let drop = (cursor - self.base_sample) as usize;
        if drop >= self.buf.len() {
            self.buf.clear();
        } else {
            self.buf.drain(..drop);
        }
        self.base_sample = cursor;
    }

    /// Bound how much this track may buffer ahead of the cursor (safety net;
    /// the grace window already keeps normal buffering below this bound).
    fn cap_depth(&mut self, cursor: u64) {
        let limit = cursor + MAX_TRACK_DEPTH_SAMPLES as u64;
        if self.buf_end() > limit {
            let excess = (self.buf_end() - limit) as usize;
            let drop = excess.min(self.buf.len());
            self.buf.drain(..drop);
            self.base_sample += drop as u64;
            self.reanchored += 1;
        }
    }
}

/// One read-only tap frame: the session-relative sample index of the first
/// sample plus each side's raw (pre-AGC) samples over exactly the span that
/// was just mixed. A side that was silent or lagging within the span is
/// zeros, so both slices always cover the same timeline span.
pub(crate) struct MixerTapFrame {
    /// Session-relative sample index of `near[0]` / `far[0]`.
    pub start_sample: u64,
    /// Raw microphone (near-end) samples over the span.
    pub near: Vec<f32>,
    /// Raw process-loopback (far-end) samples over the span.
    pub far: Vec<f32>,
}

/// Aligns and sums the mic and process-loopback tracks into one 16 kHz mono
/// stream. One instance owns one dual-track capture epoch; a resumed epoch
/// (post pause) starts with fresh, empty buffers.
pub(crate) struct TrackMixer {
    tracks: [TrackMixState; 2],
    /// Next working-rate sample to emit on the unified timeline.
    cursor: Option<u64>,
    /// Mixed samples waiting to fill a whole ~100 ms output chunk.
    pending: Vec<f32>,
    /// Session-relative sample index of `pending[0]`.
    pending_base: u64,
    /// Read-only tap for the speaker-attribution worker (`None` when the
    /// session runs without one): per-side raw samples keyed on the unified
    /// timeline, handed over a bounded channel with backpressure. Sends
    /// block when the worker lags, so no frame is ever dropped and the
    /// side-tap ring never develops a gap — which is what lets a
    /// faster-than-realtime import keep its speaker labels. Live capture
    /// never fills the channel (the worker runs well ahead of realtime), so
    /// this only paces an offline feed.
    tap: Option<SyncSender<MixerTapFrame>>,
    /// Tap frames not delivered because the worker is gone (channel
    /// disconnected: no side tap for this session kind, or a torn-down
    /// epoch).
    tap_dropped: u64,
}

impl TrackMixer {
    pub fn new() -> Self {
        Self {
            tracks: [TrackMixState::new(), TrackMixState::new()],
            cursor: None,
            pending: Vec::new(),
            pending_base: 0,
            tap: None,
            tap_dropped: 0,
        }
    }

    /// Attach the speaker-attribution tap. Called by the session pump before
    /// any audio flows; every mixed span is then mirrored to the worker.
    pub fn set_tap(&mut self, sender: SyncSender<MixerTapFrame>) {
        self.tap = Some(sender);
    }

    /// Ingest one capture chunk and return any mixed chunks it closes.
    pub fn push(&mut self, track: TrackId, chunk: &AudioChunk) -> Vec<AudioChunk> {
        let mut out = Vec::new();
        let Some(i) = slot(track) else {
            return out;
        };
        let cursor = self.cursor.unwrap_or(0);
        self.tracks[i].ingest(chunk, cursor);
        self.advance(&mut out, false);
        out
    }

    /// Mark a track as ended (its capture channel closed / device failed).
    /// The survivor then flows through without waiting for it (FR4).
    pub fn track_ended(&mut self, track: TrackId) -> Vec<AudioChunk> {
        let mut out = Vec::new();
        if let Some(i) = slot(track) {
            self.tracks[i].ended = true;
        }
        self.advance(&mut out, false);
        out
    }

    /// Drain the resampler delay lines and emit every remaining buffered
    /// sample (session stop). The final chunk may be shorter than 100 ms.
    pub fn flush(&mut self) -> Vec<AudioChunk> {
        let mut out = Vec::new();
        for t in &mut self.tracks {
            if let Some((_, rs)) = t.resampler.as_mut() {
                let mut tail = Vec::new();
                rs.finish(|s| tail.extend_from_slice(s));
                if t.anchored && !tail.is_empty() {
                    t.buf.extend_from_slice(&tail);
                }
            }
        }
        self.advance(&mut out, true);
        if !self.pending.is_empty() {
            out.push(AudioChunk {
                capture_start_ms: sample_to_ms(self.pending_base),
                pcm_data: self.pending.drain(..).collect(),
                sample_rate: MIX_SAMPLE_RATE,
                channels: 1,
            });
        }
        out
    }

    /// Advance the unified cursor as far as the live tracks safely allow and
    /// emit the mixed span as ~100 ms chunks. `force` skips the grace wait
    /// (used when flushing the tail).
    fn advance(&mut self, out: &mut Vec<AudioChunk>, force: bool) {
        if !self.tracks.iter().any(|t| t.anchored && !t.buf.is_empty()) {
            return;
        }
        if self.cursor.is_none() {
            self.cursor = self
                .tracks
                .iter()
                .filter(|t| t.anchored)
                .map(|t| t.base_sample)
                .min();
        }
        let Some(cursor) = self.cursor else {
            return;
        };

        let lead = self
            .tracks
            .iter()
            .filter(|t| t.anchored && !t.buf.is_empty())
            .map(|t| t.buf_end())
            .max()
            .unwrap_or(cursor);
        if lead <= cursor {
            return;
        }

        // Output advances on the unified timeline only once every live track
        // has covered the span, except a track lagging beyond the grace
        // window: that one is padded with silence instead of stalling the
        // stream (FR2).
        let mut target = lead;
        if !force {
            for t in &self.tracks {
                if !t.active() {
                    continue;
                }
                let cov = if t.anchored { t.buf_end() } else { cursor }.max(cursor);
                if cov < target && target - cov <= STALL_GRACE_SAMPLES {
                    target = cov;
                }
            }
        }
        if target <= cursor {
            return;
        }
        // Diagnostics: a live track still short of the target lagged beyond
        // the grace window, so its uncovered span is padded with silence.
        if !force {
            for t in &mut self.tracks {
                if t.active() {
                    let cov = if t.anchored { t.buf_end() } else { cursor }.max(cursor);
                    t.stall_padded += target.saturating_sub(cov);
                }
            }
        }

        let n = (target - cursor) as usize;
        self.update_gains(n as f32 / MIX_SAMPLE_RATE as f32);

        let mut mixed = vec![0.0f32; n];
        for t in &self.tracks {
            let start = cursor.max(t.base_sample);
            let end = target.min(t.buf_end());
            if start < end {
                let i0 = (start - t.base_sample) as usize;
                let i1 = (end - t.base_sample) as usize;
                let off = (start - cursor) as usize;
                for (k, s) in t.buf[i0..i1].iter().enumerate() {
                    mixed[off + k] += s * t.gain;
                }
            }
        }
        // Speaker-attribution tap: a read-only copy of each side's raw
        // (pre-AGC) samples over the exact span just mixed, keyed on the
        // unified timeline. `send` applies backpressure: with a live worker
        // it never blocks (the worker runs well ahead of realtime), and on a
        // faster-than-realtime offline feed it paces mixing to the worker so
        // no frame is dropped and the side-tap ring stays gap-free. A
        // disconnected receiver (no worker) fails fast and is counted.
        if let Some(tap) = self.tap.as_ref() {
            let mut frame = MixerTapFrame {
                start_sample: cursor,
                near: vec![0.0f32; n],
                far: vec![0.0f32; n],
            };
            for (i, t) in self.tracks.iter().enumerate() {
                let start = cursor.max(t.base_sample);
                let end = target.min(t.buf_end());
                if start >= end {
                    continue;
                }
                let i0 = (start - t.base_sample) as usize;
                let i1 = (end - t.base_sample) as usize;
                let off = (start - cursor) as usize;
                let dst = if i == 0 { &mut frame.near } else { &mut frame.far };
                dst[off..off + i1 - i0].copy_from_slice(&t.buf[i0..i1]);
            }
            if tap.send(frame).is_err() {
                self.tap_dropped += 1;
            }
        }
        // FR3: the summed signal never exceeds full scale.
        for s in mixed.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }

        self.cursor = Some(target);
        for t in &mut self.tracks {
            t.trim_below(target);
            t.cap_depth(target);
        }

        if self.pending.is_empty() {
            self.pending_base = cursor;
        }
        self.pending.extend_from_slice(&mixed);
        self.emit_pending(out);
    }

    /// Update the per-track AGC gains from the newest block levels. With a
    /// single live track (pass-through, FR4) the gain is reset to unity.
    fn update_gains(&mut self, dt_secs: f32) {
        if self.tracks.iter().filter(|t| t.active()).count() < 2 {
            for t in &mut self.tracks {
                t.gain = 1.0;
            }
            return;
        }
        let alpha = (1.0 - (-dt_secs / GAIN_TAU_SECS).exp()).clamp(0.0, 1.0);
        for t in &mut self.tracks {
            if t.level < NOISE_FLOOR_RMS {
                continue; // AGC hold: never amplify the noise floor.
            }
            let desired = (TARGET_RMS / t.level).clamp(MIN_GAIN, MAX_GAIN);
            t.gain += (desired - t.gain) * alpha;
        }
    }

    /// One-line diagnostics summary for the session's periodic mixer log:
    /// the output cursor plus each track's late drops, re-anchors, padded
    /// silence (stall grace timeouts in `advance`, capture gaps in `ingest`)
    /// and tap frames left undelivered (no live side-tap worker).
    pub fn stats(&self) -> String {
        let [mic, lb] = &self.tracks;
        let secs = |samples: u64| samples as f64 / MIX_SAMPLE_RATE as f64;
        format!(
            "cursor={:.2}s | mic late_dropped={} reanchored={} stall_pad={:.2}s gap_fill={:.2}s \
             | loopback late_dropped={} reanchored={} stall_pad={:.2}s gap_fill={:.2}s \
             | tap_dropped={}",
            secs(self.cursor.unwrap_or(0)),
            mic.late_dropped,
            mic.reanchored,
            secs(mic.stall_padded),
            mic.gap_filled_ms / 1000.0,
            lb.late_dropped,
            lb.reanchored,
            secs(lb.stall_padded),
            lb.gap_filled_ms / 1000.0,
            self.tap_dropped,
        )
    }

    fn emit_pending(&mut self, out: &mut Vec<AudioChunk>) {
        while self.pending.len() >= OUTPUT_CHUNK_SAMPLES {
            out.push(AudioChunk {
                capture_start_ms: sample_to_ms(self.pending_base),
                pcm_data: self.pending.drain(..OUTPUT_CHUNK_SAMPLES).collect(),
                sample_rate: MIX_SAMPLE_RATE,
                channels: 1,
            });
            self.pending_base += OUTPUT_CHUNK_SAMPLES as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Concatenate every emitted chunk's PCM.
    fn concat(chunks: &[AudioChunk]) -> Vec<f32> {
        chunks.iter().flat_map(|c| c.pcm_data.iter().copied()).collect()
    }

    fn mono(start_ms: u64, samples: Vec<f32>) -> AudioChunk {
        AudioChunk {
            capture_start_ms: start_ms,
            pcm_data: samples,
            sample_rate: 16000,
            channels: 1,
        }
    }

    fn constant(start_ms: u64, n: usize, value: f32) -> AudioChunk {
        mono(start_ms, vec![value; n])
    }

    /// A zero chunk with a single impulse at `at`. Kept small enough that the
    /// block RMS stays below the noise floor, so the AGC gain never moves and
    /// amplitudes stay exact.
    fn impulse(start_ms: u64, n: usize, at: usize, value: f32) -> AudioChunk {
        let mut pcm = vec![0.0f32; n];
        if at < n {
            pcm[at] = value;
        }
        mono(start_ms, pcm)
    }

    #[test]
    fn uneven_chunks_align_on_one_timeline() {
        let mut mixer = TrackMixer::new();
        let mut out = Vec::new();
        // Mic: 30 ms chunks with a 0.08 impulse at 0 ms; loopback: 20 ms
        // chunks with a 0.06 impulse at 100 ms. Pushed in capture order so
        // neither track races ahead of the other.
        let (mut mi, mut lj) = (0u64, 0u64);
        for t in (0..330u64).step_by(10) {
            if t % 30 == 0 && mi < 11 {
                let chunk = if mi == 0 {
                    impulse(0, 480, 0, 0.08)
                } else {
                    constant(mi * 30, 480, 0.0)
                };
                out.extend(mixer.push(TrackId::Mic, &chunk));
                mi += 1;
            }
            if t >= 100 && (t - 100) % 20 == 0 && lj < 11 {
                let start = 100 + lj * 20;
                let chunk = if lj == 0 {
                    impulse(start, 320, 0, 0.06)
                } else {
                    constant(start, 320, 0.0)
                };
                out.extend(mixer.push(TrackId::Loopback, &chunk));
                lj += 1;
            }
        }
        out.extend(mixer.flush());

        let mixed = concat(&out);
        assert!(mixed.len() >= 5280, "spans the mic timeline to 330 ms");
        assert!(
            (mixed[0] - 0.08).abs() < 0.005,
            "mic impulse stays at 0 ms, got {}",
            mixed[0]
        );
        assert!(
            (mixed[1600] - 0.06).abs() < 0.005,
            "loopback impulse lands at 100 ms regardless of chunk size, got {}",
            mixed[1600]
        );
        assert!(mixed[100].abs() < 0.005, "no bleed between impulses");
        // Output chunks target ~100 ms.
        for chunk in &out[..out.len() - 1] {
            assert_eq!(chunk.pcm_data.len(), OUTPUT_CHUNK_SAMPLES);
            assert_eq!(chunk.sample_rate, 16000);
            assert_eq!(chunk.channels, 1);
        }
    }

    #[test]
    fn overlapping_tracks_are_summed() {
        let mut mixer = TrackMixer::new();
        let mut out = Vec::new();
        // Same span, different levels: the output must carry the sum.
        out.extend(mixer.push(TrackId::Mic, &impulse(0, 480, 0, 0.08)));
        out.extend(mixer.push(TrackId::Loopback, &impulse(0, 480, 0, 0.06)));
        out.extend(mixer.flush());

        let mixed = concat(&out);
        assert!(
            (mixed[0] - 0.14).abs() < 0.01,
            "both impulses present and summed, got {}",
            mixed[0]
        );
    }

    #[test]
    fn stalled_track_is_silence_padded() {
        let mut mixer = TrackMixer::new();
        let mut out = Vec::new();
        // Loopback covers only 0..90 ms, then goes quiet (WASAPI silence).
        for i in 0..17u64 {
            out.extend(mixer.push(TrackId::Mic, &constant(i * 30, 480, 0.05)));
            if i < 3 {
                out.extend(mixer.push(TrackId::Loopback, &constant(i * 30, 480, 0.05)));
            }
        }
        out.extend(mixer.flush());

        let mixed = concat(&out);
        assert!(
            (mixed[1000] - 0.1).abs() < 0.01,
            "both tracks mixed while the loopback was live, got {}",
            mixed[1000]
        );
        assert!(
            (mixed[3000] - 0.05).abs() < 0.01,
            "the stalled loopback is silence, not a gap, got {}",
            mixed[3000]
        );
        assert!(
            (mixed[4000] - 0.05).abs() < 0.01,
            "mic keeps flowing after the stall, got {}",
            mixed[4000]
        );
    }

    #[test]
    fn gains_balance_a_loud_and_a_quiet_track() {
        let mut mixer = TrackMixer::new();
        // 2 s of audio: loud mic, quiet-but-audible loopback.
        for i in 0..67u64 {
            let _ = mixer.push(TrackId::Mic, &constant(i * 30, 480, 0.5));
            let _ = mixer.push(TrackId::Loopback, &constant(i * 30, 480, 0.05));
        }
        assert!(
            mixer.tracks[0].gain < 0.3,
            "the loud track is attenuated, got {}",
            mixer.tracks[0].gain
        );
        assert!(
            mixer.tracks[1].gain > 0.9,
            "the target-level track keeps unity gain, got {}",
            mixer.tracks[1].gain
        );
    }

    #[test]
    fn agc_holds_below_the_noise_floor() {
        let mut mixer = TrackMixer::new();
        for i in 0..67u64 {
            let _ = mixer.push(TrackId::Mic, &constant(i * 30, 480, 0.05));
            let _ = mixer.push(TrackId::Loopback, &constant(i * 30, 480, 0.0001));
        }
        assert!(
            (mixer.tracks[1].gain - 1.0).abs() < 0.02,
            "a sub-floor track is never boosted, got {}",
            mixer.tracks[1].gain
        );
    }

    #[test]
    fn resamples_44100_input() {
        let mut mixer = TrackMixer::new();
        // Loopback-only pass-through at 44.1 kHz.
        let _ = mixer.track_ended(TrackId::Mic);
        let mut out = Vec::new();
        for i in 0..100u64 {
            out.extend(mixer.push(TrackId::Loopback, &AudioChunk {
                capture_start_ms: i * 10,
                pcm_data: vec![0.05; 441],
                sample_rate: 44100,
                channels: 1,
            }));
        }
        out.extend(mixer.flush());

        let mixed = concat(&out);
        assert_eq!(out[0].sample_rate, 16000);
        assert_eq!(out[0].channels, 1);
        assert!(
            (mixed.len() as i64 - 16000).abs() < 2000,
            "1 s of 44.1 kHz audio becomes ~1 s at 16 kHz, got {}",
            mixed.len()
        );
        let peak = mixed.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.05).abs() < 0.02, "level survives resampling, got {peak}");
    }

    #[test]
    fn single_track_passes_through_untouched() {
        let mut mixer = TrackMixer::new();
        let _ = mixer.track_ended(TrackId::Loopback);
        let mut out = Vec::new();
        for i in 0..11u64 {
            out.extend(mixer.push(TrackId::Mic, &constant(i * 30, 480, 0.05)));
        }
        out.extend(mixer.flush());

        let mixed = concat(&out);
        assert_eq!(mixed.len(), 11 * 480);
        for (i, s) in mixed.iter().enumerate() {
            assert!(
                (*s - 0.05).abs() < 1e-4,
                "pass-through is unity gain at sample {i}, got {s}"
            );
        }
    }

    #[test]
    fn late_audio_is_dropped_not_mixed_retroactively() {
        let mut mixer = TrackMixer::new();
        for i in 0..34u64 {
            let _ = mixer.push(TrackId::Mic, &constant(i * 30, 480, 0.05));
        }
        assert!(mixer.cursor.unwrap() >= ms_to_sample(300));

        // Loopback shows up with audio stamped at the session start.
        let late = mixer.push(TrackId::Loopback, &impulse(0, 480, 0, 0.5));
        assert!(late.is_empty(), "late audio produces no output");
        assert_eq!(mixer.tracks[1].late_dropped, 1);
    }

    #[test]
    fn large_gap_reanchors_and_keeps_the_timeline() {
        let mut mixer = TrackMixer::new();
        let mut out = Vec::new();
        // Mic buffers 0..60 ms; the loopback only covers 0..30 ms, holding the
        // cursor back so mic keeps a stale buffered tail.
        out.extend(mixer.push(TrackId::Mic, &impulse(0, 960, 0, 0.08)));
        out.extend(mixer.push(TrackId::Loopback, &constant(0, 480, 0.0)));
        // A 5 s hole (no device data), then audio again: the mixer re-anchors
        // instead of inventing 5 s of buffered samples.
        out.extend(mixer.push(TrackId::Mic, &impulse(5000, 480, 0, 0.08)));
        assert_eq!(mixer.tracks[0].reanchored, 1);
        out.extend(mixer.flush());

        let mixed = concat(&out);
        assert!(
            (mixed[0] - 0.08).abs() < 0.005,
            "audio before the gap survives, got {}",
            mixed[0]
        );
        // The re-anchored impulse sits 5 s into the output, with silence
        // between (real gap, never a rewind).
        let offset = 5000 * 16;
        assert!(
            (mixed[offset] - 0.08).abs() < 0.005,
            "re-anchored audio keeps its capture stamp, got {}",
            mixed[offset]
        );
        assert!(mixed[offset / 2].abs() < 0.005, "the gap is real silence");
        let mut last_ms = 0u64;
        for chunk in &out {
            assert!(chunk.capture_start_ms >= last_ms, "timestamps never move back");
            last_ms = chunk.capture_start_ms;
        }
    }

    #[test]
    fn startup_offsets_are_calibrated() {
        let mut mixer = TrackMixer::new();
        let mut out = Vec::new();
        // Mic starts at 0 ms; the loopback device opens 150 ms later.
        for i in 0..6u64 {
            let chunk = if i == 0 {
                impulse(0, 480, 0, 0.08)
            } else {
                constant(i * 30, 480, 0.0)
            };
            out.extend(mixer.push(TrackId::Mic, &chunk));
        }
        for j in 0..3u64 {
            let chunk = if j == 0 {
                impulse(150, 480, 0, 0.06)
            } else {
                constant(150 + j * 30, 480, 0.0)
            };
            out.extend(mixer.push(TrackId::Loopback, &chunk));
        }
        out.extend(mixer.flush());

        assert_eq!(mixer.tracks[0].origin_ms, Some(0));
        assert_eq!(mixer.tracks[1].origin_ms, Some(150));
        let mixed = concat(&out);
        assert!((mixed[0] - 0.08).abs() < 0.005, "mic impulse at 0 ms");
        assert!(
            (mixed[2400] - 0.06).abs() < 0.005,
            "the late-started loopback keeps its 150 ms offset, got {}",
            mixed[2400]
        );
        assert!(mixed[1200].abs() < 0.005, "no fabricated audio in between");
    }
}
