// Per-side voice activity and raw-sample access for speaker attribution
// (design D2/D3): a worker thread consumes the mixer's tap frames and keeps,
// for each capture side, the smoothed VAD spans (30 ms frames through the
// configured `vad_backend`, 2-frame onset / 5-frame hangover) and a 90 s
// in-memory raw-sample ring keyed on the unified session timeline — the same
// sample coordinates as the mixed ASR stream.
//
// The worker never blocks mixing: tap frames arrive over a bounded channel
// and a dropped frame only tears the ring/VAD run (handled as a reset).
// Queries (`share`, `slice`, `active_at`) lock per-side state briefly.
//
// Far-end "is anyone talking" is the OR of `active_at(Side::Far)` and the
// render session meters (`FarEndActivity::active_at`) at the call site:
// process loopback can read silence for Teams call audio while the meters
// still report it (D2). VAD failure degrades to empty spans and attribution
// falls back to UIA (D1).

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use super::mixer::{MixerTapFrame, ms_to_sample, sample_to_ms};
use super::speaker::{FAR_END_SHARE, LIVE_FRESHNESS, LIVE_WINDOW_MS, overlap_total, push_span};
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::audio_toolkit::vad::{SmoothedVad, VoiceActivityDetector};

/// Attribution VAD smoothing (design D2): 2-frame onset, 5-frame hangover.
/// Deliberately much shorter than the transcription VAD profile — these
/// spans only say who was audible, they never gate transcription.
const SIDE_ONSET_FRAMES: usize = 2;
const SIDE_HANGOVER_FRAMES: usize = 5;

/// Raw-sample ring length per side (design parameter table): 90 s, memory
/// only, sized for embedding extraction windows plus slack.
const RING_SECONDS: u64 = 90;
const RING_SAMPLES: usize = RING_SECONDS as usize * WHISPER_SAMPLE_RATE as usize;

/// One capture side of the mixed timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Near,
    Far,
}

impl Side {
    fn index(self) -> usize {
        match self {
            Side::Near => 0,
            Side::Far => 1,
        }
    }
}

/// Packed voiced PCM and the session sample coordinate at each span boundary.
#[derive(Default)]
pub(crate) struct VoicedSamples {
    pub(crate) pcm: Vec<f32>,
    spans: Vec<(usize, u64)>,
}

impl VoicedSamples {
    fn append(&mut self, start_sample: u64, pcm: &[f32]) {
        self.spans.push((self.pcm.len(), start_sample));
        self.pcm.extend_from_slice(pcm);
    }

    /// Map a nonempty packed window back to its half-open session interval.
    pub(crate) fn bounds_ms(&self, start: usize, end: usize) -> (u64, u64) {
        let absolute = |offset| {
            let i = self.spans.partition_point(|&(first, _)| first <= offset) - 1;
            let (first, sample) = self.spans[i];
            sample + (offset - first) as u64
        };
        (sample_to_ms(absolute(start)), sample_to_ms(absolute(end - 1) + 1))
    }

    #[cfg(test)]
    pub(crate) fn contiguous(start_ms: u64, pcm: Vec<f32>) -> Self {
        Self { pcm, spans: vec![(0, ms_to_sample(start_ms))] }
    }
}

/// Builds one side's inner detector; `None` (e.g. model load failure)
/// disables span detection while raw recording continues.
pub(crate) type VadFactory = Box<dyn Fn() -> Option<Box<dyn VoiceActivityDetector>> + Send>;

/// Fixed-capacity FIFO of working-rate samples keyed on the session
/// timeline. Holds one contiguous run: a gap (dropped tap frames) discards
/// the previous run instead of ever mixing samples across the hole.
struct SampleRing {
    buf: Vec<f32>,
    cap: usize,
    /// Valid samples retained, oldest at `head`.
    len: usize,
    head: usize,
    /// Session-relative sample index of the oldest retained sample.
    run_start: u64,
}

impl SampleRing {
    fn new(capacity: usize) -> Self {
        Self {
            buf: vec![0.0; capacity],
            cap: capacity,
            len: 0,
            head: 0,
            run_start: 0,
        }
    }

    fn push(&mut self, samples: &[f32], start_sample: u64) {
        let expected = self.run_start + self.len as u64;
        if start_sample != expected {
            self.len = 0;
            self.head = 0;
            self.run_start = start_sample;
        }
        let mut pos = (self.head + self.len) % self.cap;
        for &sample in samples {
            self.buf[pos] = sample;
            pos = (pos + 1) % self.cap;
            if self.len < self.cap {
                self.len += 1;
            } else {
                // Ring full: the oldest sample is overwritten.
                self.head = (self.head + 1) % self.cap;
                self.run_start += 1;
            }
        }
    }

    /// Samples of `[start_sample, end_sample)`; `None` unless the whole
    /// range is still retained, so a caller can never get silently
    /// misaligned audio.
    fn slice_range(&self, start_sample: u64, end_sample: u64) -> Option<Vec<f32>> {
        if end_sample <= start_sample || start_sample < self.run_start {
            return None;
        }
        if end_sample > self.run_start + self.len as u64 {
            return None;
        }
        let len = (end_sample - start_sample) as usize;
        let start_pos = (self.head + (start_sample - self.run_start) as usize) % self.cap;
        let first = len.min(self.cap - start_pos);
        let mut out = self.buf[start_pos..start_pos + first].to_vec();
        out.extend_from_slice(&self.buf[..len - first]);
        Some(out)
    }
}

/// Queryable per-side state, shared between the worker (writer) and the
/// attribution call sites (readers).
struct SideState {
    /// Merged ms spans over which tap frames delivered this side's audio.
    covered: Vec<(u64, u64)>,
    /// Merged ms spans where the smoothed VAD emitted speech.
    voiced: Vec<(u64, u64)>,
    ring: SampleRing,
    /// When the newest frame arrived and the session ms it ended at.
    latest: Option<(Instant, u64)>,
}

impl SideState {
    fn new() -> Self {
        Self {
            covered: Vec::new(),
            voiced: Vec::new(),
            ring: SampleRing::new(RING_SAMPLES),
            latest: None,
        }
    }
}

/// Share of `[start_ms, end_ms]` this side was voiced, over the part tap
/// frames covered; `None` when coverage is below half (mirrors
/// `FarEndActivity::share`).
fn state_share(state: &SideState, start_ms: u64, end_ms: u64) -> Option<f64> {
    let covered = overlap_total(&state.covered, start_ms, end_ms);
    if covered == 0 || covered * 2 < end_ms.saturating_sub(start_ms) {
        return None;
    }
    Some(overlap_total(&state.voiced, start_ms, end_ms) as f64 / covered as f64)
}

/// Pure, synchronous consumer of tap frames — the thread wrapper lives in
/// [`SideTap::spawn`] and the alignment rules stay unit-testable here.
struct SideWorker {
    state: Arc<[Mutex<SideState>; 2]>,
    vads: [Option<Box<dyn VoiceActivityDetector>>; 2],
    /// Samples not yet filling a whole VAD frame, per side.
    pending: [Vec<f32>; 2],
    /// Session-relative sample index of `pending[side][0]`.
    pending_base: [u64; 2],
}

impl SideWorker {
    fn new(state: Arc<[Mutex<SideState>; 2]>, vad_factory: VadFactory) -> Self {
        let mut vads: [Option<Box<dyn VoiceActivityDetector>>; 2] = [None, None];
        for (i, vad) in vads.iter_mut().enumerate() {
            match vad_factory() {
                Some(inner) => {
                    *vad = Some(Box::new(SmoothedVad::new(
                        inner,
                        0,
                        SIDE_HANGOVER_FRAMES,
                        SIDE_ONSET_FRAMES,
                    )) as Box<dyn VoiceActivityDetector>);
                }
                None => log::warn!(
                    "side-tap VAD unavailable (side {i}); attribution falls back to UIA"
                ),
            }
        }
        Self {
            state,
            vads,
            pending: [Vec::new(), Vec::new()],
            pending_base: [0; 2],
        }
    }

    fn ingest(&mut self, frame: &MixerTapFrame) {
        self.ingest_side(Side::Near.index(), frame.start_sample, &frame.near);
        self.ingest_side(Side::Far.index(), frame.start_sample, &frame.far);
    }

    fn ingest_side(&mut self, i: usize, start_sample: u64, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let start_ms = sample_to_ms(start_sample);
        let end_ms = sample_to_ms(start_sample + samples.len() as u64);
        {
            let mut state = self.state[i].lock().expect("side tap state poisoned");
            push_span(&mut state.covered, start_ms, end_ms);
            state.ring.push(samples, start_sample);
            state.latest = Some((Instant::now(), end_ms));
        }

        // A dropped tap frame tore a hole in the stream: start a fresh frame
        // run so buffered samples never bridge across the gap.
        let expected = self.pending_base[i] + self.pending[i].len() as u64;
        if start_sample != expected {
            self.pending[i].clear();
            if let Some(vad) = self.vads[i].as_mut() {
                vad.reset();
            }
            self.pending_base[i] = start_sample;
        }

        let Some(vad) = self.vads[i].as_mut() else {
            return;
        };
        let frame_samples = vad.frame_samples();
        if frame_samples == 0 {
            return;
        }
        let mut pending = std::mem::take(&mut self.pending[i]);
        pending.extend_from_slice(samples);
        let mut consumed = 0;
        while pending.len() - consumed >= frame_samples {
            let frame_start = self.pending_base[i] + consumed as u64;
            let frame = &pending[consumed..consumed + frame_samples];
            // VAD errors degrade to noise: spans stay empty and attribution
            // falls back to UIA (D1).
            let speech = vad
                .push_frame(frame)
                .map(|decision| decision.is_speech())
                .unwrap_or(false);
            if speech {
                let mut state = self.state[i].lock().expect("side tap state poisoned");
                push_span(
                    &mut state.voiced,
                    sample_to_ms(frame_start),
                    sample_to_ms(frame_start + frame_samples as u64),
                );
            }
            consumed += frame_samples;
        }
        pending.drain(..consumed);
        self.pending[i] = pending;
        self.pending_base[i] += consumed as u64;
    }
}

/// Thread-safe handle over the tap worker. The session pump hands tap
/// frames to the bounded channel; this side only answers queries.
pub(crate) struct SideTap {
    state: Arc<[Mutex<SideState>; 2]>,
    worker: Option<JoinHandle<()>>,
}

impl SideTap {
    /// Start the worker. It lives until `receiver` closes (the mixer's
    /// sender is dropped with the session): a new capture epoch gets a fresh
    /// [`SideTap`] while clusters and voice profiles persist (D3).
    pub(crate) fn spawn(receiver: Receiver<MixerTapFrame>, vad_factory: VadFactory) -> Self {
        let state: Arc<[Mutex<SideState>; 2]> = Arc::new([
            Mutex::new(SideState::new()),
            Mutex::new(SideState::new()),
        ]);
        let worker = {
            let state = Arc::clone(&state);
            std::thread::Builder::new()
                .name("side-tap".into())
                .spawn(move || {
                    let mut worker = SideWorker::new(state, vad_factory);
                    while let Ok(frame) = receiver.recv() {
                        worker.ingest(&frame);
                    }
                })
                .ok()
        };
        Self { state, worker }
    }

    /// Share of `[start_ms, end_ms]` in which this side was voiced, over the
    /// part tap frames covered; `None` when coverage is below half.
    pub(crate) fn share(&self, side: Side, start_ms: u64, end_ms: u64) -> Option<f64> {
        let state = self.state[side.index()].lock().expect("side tap state poisoned");
        state_share(&state, start_ms, end_ms)
    }

    /// Raw working-rate samples of this side over `[start_ms, end_ms)`, from
    /// the in-memory ring; `None` when any part of the range is missing.
    pub(crate) fn slice(&self, side: Side, start_ms: u64, end_ms: u64) -> Option<Vec<f32>> {
        let state = self.state[side.index()].lock().expect("side tap state poisoned");
        state
            .ring
            .slice_range(ms_to_sample(start_ms), ms_to_sample(end_ms))
    }

    /// Intersect VAD spans with both the request and the retained ring run.
    pub(crate) fn voiced_slice(&self, side: Side, start_ms: u64, end_ms: u64) -> VoicedSamples {
        let state = self.state[side.index()].lock().expect("side tap state poisoned");
        let ring = &state.ring;
        let first = state.voiced.partition_point(|&(_, end)| end <= start_ms);
        let mut voiced = VoicedSamples::default();
        for &(from, to) in &state.voiced[first..] {
            if from >= end_ms {
                break;
            }
            let start = ms_to_sample(from.max(start_ms)).max(ring.run_start);
            let end = ms_to_sample(to.min(end_ms)).min(ring.run_start + ring.len as u64);
            if let Some(samples) = ring.slice_range(start, end) {
                voiced.append(start, &samples);
            }
        }
        voiced
    }

    /// A complete fresh window on the capture clock for a live identity probe.
    pub(crate) fn probe_samples(&self, side: Side, now: Instant) -> Option<Vec<f32>> {
        let state = self.state[side.index()].lock().expect("side tap state poisoned");
        let (seen, end) = state.latest?;
        if now.saturating_duration_since(seen) > LIVE_FRESHNESS {
            return None;
        }
        state.ring.slice_range(ms_to_sample(end.checked_sub(1500)?), ms_to_sample(end))
    }

    /// Whether this side is voiced "now": the smoothed share over the last
    /// [`LIVE_WINDOW_MS`], `None` without fresh samples. Call sites merge the
    /// far side with the render session meters (D2: either being true means
    /// far-end voice).
    pub(crate) fn active_at(&self, side: Side, now: Instant) -> Option<bool> {
        let state = self.state[side.index()].lock().expect("side tap state poisoned");
        let (seen, end) = state.latest?;
        if now.saturating_duration_since(seen) > LIVE_FRESHNESS {
            return None;
        }
        let start = end.saturating_sub(LIVE_WINDOW_MS);
        state_share(&state, start, end).map(|share| share >= FAR_END_SHARE)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::sync_channel;

    use crate::adapters::AudioChunk;
    use crate::audio_toolkit::audio::TrackId;
    use crate::audio_toolkit::vad::VadFrame;

    use anyhow::Result;

    use crate::listen::mixer::{TAP_CHANNEL_FRAMES, TrackMixer};
    use super::*;

    /// Inner detector replaying a scripted voice/no-voice sequence over
    /// real-sized 480-sample frames.
    struct ScriptedSideVad {
        script: VecDeque<bool>,
    }

    impl ScriptedSideVad {
        fn new(script: &[bool]) -> Self {
            Self {
                script: script.iter().copied().collect(),
            }
        }
    }

    impl VoiceActivityDetector for ScriptedSideVad {
        fn push_frame<'a>(&'a mut self, frame: &'a [f32]) -> Result<VadFrame<'a>> {
            if self.script.pop_front().unwrap_or(false) {
                Ok(VadFrame::Speech(frame))
            } else {
                Ok(VadFrame::Noise)
            }
        }

        fn frame_samples(&self) -> usize {
            480
        }
    }

    /// A worker whose sides replay `near`/`far` scripts, plus a query handle
    /// over the same shared state.
    fn scripted_worker(near: &[bool], far: &[bool]) -> (Arc<[Mutex<SideState>; 2]>, SideWorker) {
        let scripts = [near.to_vec(), far.to_vec()];
        let call = AtomicUsize::new(0);
        let factory: VadFactory = Box::new(move || {
            let script = &scripts[call.fetch_add(1, Ordering::SeqCst) % 2];
            Some(Box::new(ScriptedSideVad::new(script)) as Box<dyn VoiceActivityDetector>)
        });
        let state: Arc<[Mutex<SideState>; 2]> = Arc::new([
            Mutex::new(SideState::new()),
            Mutex::new(SideState::new()),
        ]);
        let worker = SideWorker::new(Arc::clone(&state), factory);
        (state, worker)
    }

    /// A query handle over pre-built state (no worker thread).
    fn handle(state: Arc<[Mutex<SideState>; 2]>) -> SideTap {
        SideTap { state, worker: None }
    }

    fn tap(start_sample: u64, samples: usize, near: f32, far: f32) -> MixerTapFrame {
        MixerTapFrame {
            start_sample,
            near: vec![near; samples],
            far: vec![far; samples],
        }
    }

    /// A 30 ms silent 16 kHz chunk stamped at `start_ms`.
    fn silent(start_ms: u64) -> AudioChunk {
        AudioChunk {
            capture_start_ms: start_ms,
            pcm_data: vec![0.0; 480],
            sample_rate: 16000,
            channels: 1,
        }
    }

    /// A 30 ms chunk whose first sample carries a marker value. Single-track
    /// pass-through (unity gain, no resampling at 16 kHz) keeps it exact at
    /// that capture position on the unified timeline.
    fn marked(start_ms: u64, value: f32) -> AudioChunk {
        let mut pcm = vec![0.0f32; 480];
        pcm[0] = value;
        AudioChunk {
            capture_start_ms: start_ms,
            pcm_data: pcm,
            sample_rate: 16000,
            channels: 1,
        }
    }

    /// Forward every queued tap frame to the worker. Draining after each
    /// mixer push mirrors the real pump and keeps the bounded channel from
    /// dropping frames mid-test.
    fn drain_tap(rx: &Receiver<MixerTapFrame>, worker: &mut SideWorker) {
        while let Ok(frame) = rx.try_recv() {
            worker.ingest(&frame);
        }
    }

    // One 150 ms tap frame: near speech confirmed on the second voiced frame
    // (onset 2) and held through the 5-frame hangover; far stays quiet.
    #[test]
    fn smoothed_spans_recorded_per_side() {
        let (state, mut worker) = scripted_worker(
            &[false, true, true, false, false],
            &[false, false, false, false, false],
        );
        worker.ingest(&tap(0, 2400, 1.0, -1.0));

        // Inspect state inside a scope: the guards must drop before the
        // handle queries below lock the same mutexes again.
        {
            let near = state[Side::Near.index()].lock().unwrap();
            assert_eq!(near.covered, vec![(0, 150)]);
            assert_eq!(near.voiced, vec![(60, 150)]);
            let far = state[Side::Far.index()].lock().unwrap();
            assert_eq!(far.covered, vec![(0, 150)]);
            assert!(far.voiced.is_empty());
        }

        let tap = handle(Arc::clone(&state));
        let near_share = tap.share(Side::Near, 0, 150).unwrap();
        assert!((near_share - 0.6).abs() < 1e-9);
        assert_eq!(tap.share(Side::Far, 0, 150), Some(0.0));
        // No coverage at all / below half -> None.
        assert_eq!(tap.share(Side::Near, 150, 300), None);
        assert_eq!(tap.share(Side::Near, 100, 300), None);

        // Live window: the only data is fresh, so the shares decide.
        let now = Instant::now();
        assert_eq!(tap.active_at(Side::Near, now), Some(true));
        assert_eq!(tap.active_at(Side::Far, now), Some(false));
    }

    // A single voiced frame never confirms the 2-frame onset: no span.
    #[test]
    fn single_voice_frame_does_not_open_a_span() {
        let (state, mut worker) = scripted_worker(&[false, true, false], &[]);
        worker.ingest(&tap(0, 1440, 1.0, 0.0));

        let tap = handle(state);
        assert_eq!(tap.share(Side::Near, 0, 90), Some(0.0));
    }

    // A fresh handle has no samples, so there is no live answer either.
    #[test]
    fn active_at_without_samples_is_none() {
        let (state, _) = scripted_worker(&[], &[]);
        let tap = handle(state);
        assert_eq!(tap.active_at(Side::Near, Instant::now()), None);
        assert_eq!(tap.share(Side::Near, 0, 1000), None);
    }

    // `slice` returns exact samples fed; a range not fully retained is None.
    #[test]
    fn slice_returns_contiguous_samples() {
        let (state, mut worker) = scripted_worker(&[], &[]);
        worker.ingest(&tap(0, 1600, 1.0, 2.0));
        worker.ingest(&tap(1600, 1600, 3.0, 4.0));

        let tap = handle(state);
        let near = tap.slice(Side::Near, 0, 100).unwrap();
        assert_eq!(near.len(), 1600);
        assert!(near.iter().all(|&x| x == 1.0));

        let near = tap.slice(Side::Near, 50, 150).unwrap();
        assert_eq!(near.len(), 1600);
        assert_eq!(near[0], 1.0);
        assert_eq!(near[799], 1.0);
        assert_eq!(near[800], 3.0);
        assert_eq!(near[1599], 3.0);

        assert_eq!(tap.slice(Side::Far, 0, 200).unwrap().len(), 3200);
        // Past the newest sample / beyond the covered run.
        assert_eq!(tap.slice(Side::Near, 150, 250), None);
        assert_eq!(tap.slice(Side::Near, 300, 400), None);
    }

    #[test]
    fn voiced_windows_keep_absolute_times_across_silence_and_ring_edges() {
        let (state, _) = scripted_worker(&[], &[]);
        {
            let mut far = state[Side::Far.index()].lock().unwrap();
            far.ring.push(&vec![1.0; 4800], ms_to_sample(500));
            far.voiced = vec![(450, 550), (650, 900)];
        }
        let samples = handle(state).voiced_slice(Side::Far, 480, 810);
        assert_eq!(samples.pcm.len(), 3200);
        assert_eq!(samples.bounds_ms(0, 800), (500, 550));
        assert_eq!(samples.bounds_ms(800, 3200), (650, 800));
        assert_eq!(samples.bounds_ms(400, 1600), (525, 700));
    }

    // The ring wraps by overwriting the oldest samples; a request reaching
    // behind the retained run is rejected instead of misaligned.
    #[test]
    fn sample_ring_wraps_and_drops_oldest() {
        let mut ring = SampleRing::new(10);
        ring.push(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 0);
        ring.push(&[7.0, 8.0, 9.0, 10.0], 6);
        assert_eq!(
            ring.slice_range(0, 10).unwrap(),
            (1..=10).map(|v| v as f32).collect::<Vec<_>>()
        );

        ring.push(&[11.0, 12.0], 10);
        assert_eq!(
            ring.slice_range(2, 12).unwrap(),
            [3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]
        );
        assert_eq!(ring.slice_range(1, 11), None);
        assert_eq!(ring.slice_range(2, 13), None);
    }

    // A dropped tap frame splits coverage and discards the torn ring run.
    #[test]
    fn dropped_frame_gap_splits_coverage() {
        let (state, mut worker) = scripted_worker(&[], &[]);
        worker.ingest(&tap(0, 1600, 1.0, 0.0));
        worker.ingest(&tap(4800, 1600, 1.0, 0.0));

        let near = state[Side::Near.index()].lock().unwrap();
        assert_eq!(near.covered, vec![(0, 100), (300, 400)]);
        // Only the newest run is retained.
        assert_eq!(
            near.ring
                .slice_range(ms_to_sample(300), ms_to_sample(400))
                .unwrap()
                .len(),
            1600
        );
        assert_eq!(
            near.ring
                .slice_range(ms_to_sample(0), ms_to_sample(100)),
            None
        );
    }

    // Coverage across a gap still answers when the covered share reaches
    // half of the query span.
    #[test]
    fn share_across_gap_matches_coverage_rule() {
        let (state, mut worker) = scripted_worker(&[], &[]);
        worker.ingest(&tap(0, 1600, 1.0, 0.0));
        worker.ingest(&tap(4800, 1600, 1.0, 0.0));

        let tap = handle(state);
        // Covered 200 ms of a 400 ms span: exactly half, so answerable.
        assert_eq!(tap.share(Side::Near, 0, 400), Some(0.0));
        // Covered 200 ms of a 500 ms span: below half -> None.
        assert_eq!(tap.share(Side::Near, 0, 500), None);
    }

    // A failed VAD factory keeps raw recording and coverage; spans just
    // stay empty so attribution falls back to UIA (D1).
    #[test]
    fn vad_failure_keeps_raw_recording() {
        let state: Arc<[Mutex<SideState>; 2]> = Arc::new([
            Mutex::new(SideState::new()),
            Mutex::new(SideState::new()),
        ]);
        let mut worker = SideWorker::new(Arc::clone(&state), Box::new(|| None));
        worker.ingest(&tap(0, 2400, 1.0, -1.0));

        let tap = handle(state);
        assert_eq!(tap.share(Side::Near, 0, 150), Some(0.0));
        assert_eq!(tap.slice(Side::Near, 0, 150).unwrap().len(), 2400);
    }

    // The spawned worker drains the channel and stops when the mixer side
    // closes it (session end / new epoch).
    #[test]
    fn spawn_ends_when_channel_closes() {
        let (tx, rx) = sync_channel::<MixerTapFrame>(TAP_CHANNEL_FRAMES);
        let mut side_tap = SideTap::spawn(rx, Box::new(|| None));
        tx.send(tap(0, 1600, 1.0, 0.0)).unwrap();
        drop(tx);
        side_tap.worker.take().unwrap().join().unwrap();

        assert_eq!(side_tap.share(Side::Near, 0, 100), Some(0.0));
        assert_eq!(side_tap.slice(Side::Near, 0, 100).unwrap().len(), 1600);
    }

    // End-to-end coordinate alignment: markers injected into the far track
    // at known capture times land at the same session-ms in the tap stream,
    // so a segment-time query containing a marker hits it at the exact
    // sample offset.
    #[test]
    fn far_track_marker_aligns_on_the_session_timeline() {
        let (tx, rx) = sync_channel::<MixerTapFrame>(TAP_CHANNEL_FRAMES);
        let mut mixer = TrackMixer::new();
        mixer.set_tap(tx);
        // Far-only epoch (mic device already gone): pure pass-through.
        let _ = mixer.track_ended(TrackId::Mic);
        let (state, mut worker) = scripted_worker(&[], &[true; 10]);

        // Markers at 0 ms (0.08) and 90 ms (0.06), silence in between and
        // after, out to 300 ms in 30 ms blocks.
        let _ = mixer.push(TrackId::Loopback, &marked(0, 0.08));
        drain_tap(&rx, &mut worker);
        for ms in (30..90).step_by(30) {
            let _ = mixer.push(TrackId::Loopback, &silent(ms));
            drain_tap(&rx, &mut worker);
        }
        let _ = mixer.push(TrackId::Loopback, &marked(90, 0.06));
        drain_tap(&rx, &mut worker);
        for ms in (120..300).step_by(30) {
            let _ = mixer.push(TrackId::Loopback, &silent(ms));
            drain_tap(&rx, &mut worker);
        }
        let _ = mixer.flush();
        drain_tap(&rx, &mut worker);

        {
            let far = state[Side::Far.index()].lock().unwrap();
            assert_eq!(far.covered, vec![(0, 300)]);
        }

        let tap = handle(Arc::clone(&state));
        // Marker A: a segment spanning [0, 30 ms) starts on the marker.
        let head = tap.slice(Side::Far, 0, 30).unwrap();
        assert_eq!(head.len(), 480);
        assert_eq!(head[0], 0.08);

        // Marker B: a segment-time range containing it (60..100 ms) lands
        // the marker at its exact offset inside the queried window.
        let window = tap.slice(Side::Far, 60, 100).unwrap();
        assert_eq!(window.len(), 640);
        assert_eq!(window[(90 - 60) * 16], 0.06);

        // One contiguous run: both markers sit at their session-ms offsets.
        let full = tap.slice(Side::Far, 0, 300).unwrap();
        assert_eq!(full.len(), 4800);
        assert_eq!(full[0], 0.08);
        assert_eq!(full[90 * 16], 0.06);

        // All-true scripted VAD: voiced everywhere except the 2-frame onset
        // (0..30 ms), so shares follow the coverage rule.
        assert!((tap.share(Side::Far, 0, 300).unwrap() - 0.9).abs() < 1e-9);
        assert!((tap.share(Side::Far, 60, 100).unwrap() - 1.0).abs() < 1e-9);

        // Far-only markers never leak across sides.
        let near = tap.slice(Side::Near, 0, 30).unwrap();
        assert!(near.iter().all(|&s| s == 0.0));
    }

    // Faster-than-realtime feeding must never lose a tap frame (the offline
    // import case, task 2.3). The mixer applies backpressure on the tap
    // channel, so even when the worker drains on its own thread slower than
    // the feed produces, every frame still arrives and the worker's ring
    // never develops a gap. The consumer asserts the frames form one
    // contiguous run: a dropped frame would leave a jump in `start_sample`.
    #[test]
    fn tap_backpressure_never_drops_a_frame_under_fast_feeding() {
        let (tx, rx) = sync_channel::<MixerTapFrame>(TAP_CHANNEL_FRAMES);
        let mut mixer = TrackMixer::new();
        mixer.set_tap(tx);
        // Far-only epoch (no mic): a straight pass-through, so every fed
        // 30 ms chunk advances the mixer and traces one tap frame.
        let _ = mixer.track_ended(TrackId::Mic);

        let consumer = std::thread::spawn(move || {
            let mut frames: Vec<(u64, u64)> = Vec::new();
            while let Ok(frame) = rx.recv() {
                frames.push((frame.start_sample, frame.near.len() as u64));
            }
            frames
        });

        // 300 x 30 ms fed as fast as the loop runs (far faster than realtime).
        let chunks: u64 = 300;
        for ms in (0..chunks * 30).step_by(30) {
            let _ = mixer.push(TrackId::Loopback, &marked(ms, 0.5));
        }
        let _ = mixer.flush();
        drop(mixer); // closes the tap channel; the consumer then finishes

        let frames = consumer.join().unwrap();
        assert!(!frames.is_empty(), "the worker must receive the fed frames");
        let covered: u64 = frames.iter().map(|(_, len)| *len).sum();
        assert_eq!(
            covered,
            chunks * 480,
            "every fed sample must reach the worker exactly once"
        );
        for pair in frames.windows(2) {
            assert_eq!(
                pair[0].0 + pair[0].1,
                pair[1].0,
                "tap frames must be contiguous; a dropped frame leaves a gap"
            );
        }
    }

    // Pause/resume starts a fresh capture epoch: a new mixer taps a new
    // worker while the session clock (capture_start_ms) keeps running, so
    // the new epoch's coverage starts at the resume point, its VAD re-arms,
    // and it never serves samples from before the resume.
    #[test]
    fn new_epoch_after_resume_starts_at_the_resume_point() {
        // Epoch 1: far markers at 0..150 ms.
        let (tx1, rx1) = sync_channel::<MixerTapFrame>(TAP_CHANNEL_FRAMES);
        let mut mixer1 = TrackMixer::new();
        mixer1.set_tap(tx1);
        let _ = mixer1.track_ended(TrackId::Mic);
        let (state1, mut worker1) = scripted_worker(&[], &[true; 5]);

        let _ = mixer1.push(TrackId::Loopback, &marked(0, 0.08));
        drain_tap(&rx1, &mut worker1);
        for ms in (30..150).step_by(30) {
            let _ = mixer1.push(TrackId::Loopback, &silent(ms));
            drain_tap(&rx1, &mut worker1);
        }
        let _ = mixer1.flush();
        drain_tap(&rx1, &mut worker1);
        // Pausing drops the epoch's mixer, which owns and closes the tap
        // channel (the spawned worker exits with it).
        drop(mixer1);

        // Epoch 2: a fresh mixer and worker; capture stamps continue on the
        // session clock at 150 ms.
        let (tx2, rx2) = sync_channel::<MixerTapFrame>(TAP_CHANNEL_FRAMES);
        let mut mixer2 = TrackMixer::new();
        mixer2.set_tap(tx2);
        let _ = mixer2.track_ended(TrackId::Mic);
        let (state2, mut worker2) = scripted_worker(&[], &[true; 5]);

        let _ = mixer2.push(TrackId::Loopback, &marked(150, 0.05));
        drain_tap(&rx2, &mut worker2);
        for ms in (180..300).step_by(30) {
            let _ = mixer2.push(TrackId::Loopback, &silent(ms));
            drain_tap(&rx2, &mut worker2);
        }
        let _ = mixer2.flush();
        drain_tap(&rx2, &mut worker2);

        {
            let far = state2[Side::Far.index()].lock().unwrap();
            // Coverage begins at the resume point, not at session zero.
            assert_eq!(far.covered, vec![(150, 300)]);
            // A fresh VAD re-arms its onset after the epoch switch.
            assert_eq!(far.voiced, vec![(180, 300)]);
            assert_eq!(far.ring.run_start, ms_to_sample(150));
        }

        let tap1 = handle(state1);
        let tap2 = handle(state2);
        // Epoch 1 keeps its own timeline.
        assert_eq!(tap1.slice(Side::Far, 0, 30).unwrap()[0], 0.08);
        // Epoch 2 answers queries on the continuous session timeline...
        assert_eq!(tap2.slice(Side::Far, 150, 180).unwrap()[0], 0.05);
        // ...and never serves samples from before the resume.
        assert_eq!(tap2.slice(Side::Far, 0, 150), None);
        assert!((tap2.share(Side::Far, 150, 300).unwrap() - 0.8).abs() < 1e-9);
    }
}
