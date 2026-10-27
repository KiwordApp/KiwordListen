//! Generic external-audio session pipeline.
//!
//! Turns raw capture frames from any external source (process loopback,
//! microphone bridges, ...) into final transcript segments while owning all
//! audio semantics: downmix, resampling to 16 kHz mono, VAD smoothing and
//! endpointing, segment lifecycle, and a global single-engine FIFO scheduler.
//!
//! The module is intentionally free of product concepts (no meeting modes,
//! storage, speakers, or Tauri UI state). Capture adapters only submit
//! [`ExternalAudioFrame`]s and consume [`SessionEvent`]s. Delivering
//! [`TranscriptSegment`]s to the frontend is the caller's job.
//!
//! Timestamps are always on the capture timeline: `start_ms`/`end_ms` are
//! derived from the frame stamps at segmentation time, never from ASR
//! completion time, and VAD-filtered silence never collapses the timeline.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use log::{debug, warn};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::resampler::FrameResampler;
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::audio_toolkit::vad::{
    frames_for_duration_ms, SmoothedVad, VadFrame, VoiceActivityDetector,
    VAD_OFFLINE_HANGOVER_MS, VAD_ONSET_MS, VAD_PREFILL_MS,
};

/// Monotonic identifier shared by every frame and segment of one session.
pub type SessionId = u64;

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_session_id() -> SessionId {
    NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)
}

/// Audio source of a frame/segment. Capture-specific, but a plain audio
/// concept so the module stays generic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
pub enum TrackId {
    Mic,
    Loopback,
    /// Pre-mixed microphone + loopback stream. Used when a session feeds a
    /// single mixed timeline (see `listen::mixer::TrackMixer`) into one ASR
    /// pipeline instead of one pipeline per capture track.
    Mixed,
}

/// Raw capture frame submitted by an adapter. The PCM is interleaved in the
/// device's native rate/channel count; timestamps are milliseconds on the
/// session's monotonic capture timeline.
#[derive(Debug, Clone)]
pub struct ExternalAudioFrame {
    pub session_id: SessionId,
    pub track_id: TrackId,
    pub capture_start_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm: Vec<f32>,
}

/// Final output of the session. `chapter_boundary` marks a sustained
/// no-speech pause; such markers carry empty text and `is_final == false`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
pub struct TranscriptSegment {
    pub session_id: SessionId,
    pub track_id: TrackId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub is_final: bool,
    pub chapter_boundary: bool,
}

/// Audio-side session configuration. Only audio semantics, no product
/// concepts.
#[derive(Debug, Clone, Copy)]
pub struct SessionOptions {
    /// Sustained non-speech duration that closes an open segment.
    pub endpoint_silence_ms: u64,
    /// Sustained non-speech duration that emits one chapter-boundary marker
    /// per pause. `None` disables chapter markers.
    pub chapter_silence_ms: Option<u64>,
    /// Latency safety limit for a single segment. Never the normal
    /// segmentation mechanism.
    pub max_segment_ms: Option<u64>,
}

/// A segment closed by the endpointer and waiting for ASR. Internal handoff
/// between the segmenter and the scheduler.
#[derive(Debug)]
pub struct ReadySegment {
    pub track_id: TrackId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub chapter_boundary: bool,
    /// 16 kHz mono PCM. Empty for chapter-boundary markers.
    pub pcm: Vec<f32>,
}

/// ASR failure details. `retryable` distinguishes transient engine issues
/// from permanent ones so the caller can decide to retry or surface a loss.
#[derive(Debug, Clone)]
pub struct TranscribeError {
    pub message: String,
    pub retryable: bool,
}

/// A final segment whose transcription failed. The PCM and capture-time
/// range are returned so the audio is never silently lost.
#[derive(Debug, Clone)]
pub struct FailedSegment {
    pub session_id: SessionId,
    pub track_id: TrackId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub pcm: Vec<f32>,
    pub retryable: bool,
    pub error: String,
}

/// Events delivered to the session consumer, in FIFO order.
#[derive(Debug, Clone)]
pub enum SessionEvent {
    /// Final transcript for one VAD segment, or a chapter-boundary marker.
    Transcript(TranscriptSegment),
    /// A segment failed ASR; its audio is preserved for retry or auditing.
    Failed(FailedSegment),
}

/// Creates one independent VAD detector per track. Detectors are stateful
/// and cannot be shared, so the session needs a factory instead of an
/// instance.
pub type VadFactory = Arc<dyn Fn() -> Result<Box<dyn VoiceActivityDetector>> + Send + Sync>;

/// Blocking ASR step invoked serially by the scheduler. Implemented by the
/// caller around `TranscriptionManager::transcribe`.
pub type SegmentTranscriber =
    Arc<dyn Fn(Vec<f32>) -> Result<String, TranscribeError> + Send + Sync>;

/// Optional async text post-processing applied to every successful
/// transcription (text correction/polishing). On failure the raw text is
/// kept.
pub type PostProcessor =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String>> + Send>> + Send + Sync>;

/// Milliseconds per sample at the pipeline's working rate (16 kHz).
const MS_PER_SAMPLE: f64 = 1000.0 / WHISPER_SAMPLE_RATE as f64;
/// Resampler output framing; VAD frames are sliced from this stream.
const SEGMENTER_FRAME_DURATION: Duration = Duration::from_millis(30);
/// A capture stamp this far ahead of the local cursor indicates a capture
/// hiccup; the cursor re-anchors to the new stamp instead of inventing time.
/// Must stay well above the pipeline's internal buffering lag (resampler
/// chunking plus VAD framing, ~90 ms) so continuous audio never re-anchors.
const GAP_RE_ANCHOR_MS: f64 = 250.0;
/// Frame backpressure: capture threads block (never drop) when full.
const FRAME_CHANNEL_CAPACITY: usize = 512;
/// Pending finals allowed before segmentation stalls behind the scheduler.
const SEGMENT_CHANNEL_CAPACITY: usize = 256;

fn to_ms(capture_time: f64) -> u64 {
    capture_time.round().max(0.0) as u64
}

/// Average interleaved PCM down to mono. A ragged trailing partial frame is
/// dropped (sub-frame, inaudible).
fn to_mono(pcm: &[f32], channels: u16) -> Vec<f32> {
    if channels <= 1 {
        return pcm.to_vec();
    }
    let channels = channels as usize;
    pcm.chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}

struct OpenSegment {
    start_ms: u64,
    end_ms: u64,
    pcm: Vec<f32>,
}

/// Per-track endpointer: resampler + smoothed VAD + segment lifecycle.
///
/// Pure and synchronous; all timestamp rules live here. One instance per
/// track, owned by the session's ingest task.
pub struct TrackSegmenter {
    session_id: SessionId,
    track_id: TrackId,
    options: SessionOptions,
    resampler: Option<(u32, FrameResampler)>,
    vad: SmoothedVad,
    /// Samples waiting to fill one VAD-sized frame.
    vad_buf: Vec<f32>,
    frame_samples: usize,
    /// Capture time of the first sample of the next VAD frame to process.
    cursor_ms: f64,
    anchored: bool,
    open: Option<OpenSegment>,
    /// End of the previously closed segment; new segments never start
    /// before it (prefill after a safety close must not duplicate audio).
    last_end_ms: Option<u64>,
    /// Continuous non-speech duration since the last speech output.
    silence_ms: f64,
    chapter_fired: bool,
}

impl TrackSegmenter {
    pub fn new(
        session_id: SessionId,
        track_id: TrackId,
        options: &SessionOptions,
        vad: Box<dyn VoiceActivityDetector>,
    ) -> Self {
        let frame_samples = vad.frame_samples();
        // Handy's canonical smoothing profile: 450 ms prefill, 60 ms onset,
        // 450 ms hangover. Endpointing below builds on top of this.
        let vad = SmoothedVad::new(
            vad,
            frames_for_duration_ms(VAD_PREFILL_MS, frame_samples),
            frames_for_duration_ms(VAD_OFFLINE_HANGOVER_MS, frame_samples),
            frames_for_duration_ms(VAD_ONSET_MS, frame_samples),
        );
        Self {
            session_id,
            track_id,
            options: *options,
            resampler: None,
            vad,
            vad_buf: Vec::new(),
            frame_samples,
            cursor_ms: 0.0,
            anchored: false,
            open: None,
            last_end_ms: None,
            silence_ms: 0.0,
            chapter_fired: false,
        }
    }

    pub fn track_id(&self) -> TrackId {
        self.track_id
    }

    /// Ingest one raw capture frame; returns segments closed by this frame.
    pub fn push(&mut self, frame: &ExternalAudioFrame) -> Result<Vec<ReadySegment>> {
        let mut ready = Vec::new();
        // Stale frames from a previous session must never enter the timeline.
        if frame.session_id != self.session_id {
            debug!("dropping stale frame for session {}", frame.session_id);
            return Ok(ready);
        }
        if frame.pcm.is_empty() || frame.sample_rate == 0 || frame.channels == 0 {
            return Ok(ready);
        }

        let stamp = frame.capture_start_ms as f64;
        if !self.anchored || stamp > self.cursor_ms + GAP_RE_ANCHOR_MS {
            // Anchor on the first frame and re-anchor only on real gaps so
            // the resampler's constant latency never skews the timeline.
            self.cursor_ms = stamp;
            self.anchored = true;
        }

        let mono = to_mono(&frame.pcm, frame.channels);
        // Build the resampler from the frame's real device rate (and rebuild
        // on a mid-stream rate change; the few buffered samples are dropped).
        if self
            .resampler
            .as_ref()
            .map_or(true, |(rate, _)| *rate != frame.sample_rate)
        {
            self.resampler = Some((
                frame.sample_rate,
                FrameResampler::new(
                    frame.sample_rate as usize,
                    WHISPER_SAMPLE_RATE as usize,
                    SEGMENTER_FRAME_DURATION,
                ),
            ));
        }
        let mut resampled = Vec::new();
        if let Some((_, resampler)) = self.resampler.as_mut() {
            resampler.push(&mono, |samples| {
                resampled.extend_from_slice(samples);
            });
        }
        self.feed_vad(&resampled, &mut ready)?;
        Ok(ready)
    }

    /// Drain the resampler delay line and flush a partially open segment.
    /// Called when the session stops (endpointing rule 6).
    pub fn flush(&mut self) -> Vec<ReadySegment> {
        let mut ready = Vec::new();
        let mut resampled = Vec::new();
        if let Some((_, resampler)) = self.resampler.as_mut() {
            resampler.finish(|samples| {
                resampled.extend_from_slice(samples);
            });
        }
        // A VAD failure here must not discard the already-captured open
        // segment below; log and keep flushing.
        if let Err(err) = self.feed_vad(&resampled, &mut ready) {
            warn!("VAD failed during flush on track {:?}: {err}", self.track_id);
        }
        if let Some(open) = self.open.take() {
            self.last_end_ms = Some(open.end_ms);
            ready.push(ReadySegment {
                track_id: self.track_id,
                start_ms: open.start_ms,
                end_ms: open.end_ms,
                chapter_boundary: false,
                pcm: open.pcm,
            });
        }
        ready
    }

    fn feed_vad(&mut self, samples: &[f32], ready: &mut Vec<ReadySegment>) -> Result<()> {
        self.vad_buf.extend_from_slice(samples);
        while self.vad_buf.len() >= self.frame_samples {
            // Copy the frame out so the VAD's returned borrow releases self.
            let frame: Vec<f32> = self.vad_buf[..self.frame_samples].to_vec();
            match self.vad.push_frame(&frame)? {
                VadFrame::Speech(chunk) => {
                    let chunk = chunk.to_vec();
                    self.on_speech(&chunk, ready);
                }
                VadFrame::Noise => self.on_noise(ready),
            }
            self.vad_buf.drain(..self.frame_samples);
        }
        Ok(())
    }

    /// A speech chunk covers prefill + current frame, i.e. the audio range
    /// `[cursor + frame_ms - chunk_ms, cursor + frame_ms)`.
    fn on_speech(&mut self, chunk: &[f32], ready: &mut Vec<ReadySegment>) {
        let frame_ms = self.frame_samples as f64 * MS_PER_SAMPLE;
        let chunk_end = self.cursor_ms + frame_ms;
        let chunk_start = chunk_end - chunk.len() as f64 * MS_PER_SAMPLE;
        self.cursor_ms = chunk_end;
        self.silence_ms = 0.0;
        self.chapter_fired = false;

        match &mut self.open {
            Some(open) => {
                open.pcm.extend_from_slice(chunk);
                open.end_ms = to_ms(chunk_end);
            }
            None => {
                // Clamp against the previous segment so prefill buffered
                // across a safety close cannot duplicate audio.
                let start = self.last_end_ms.map_or(chunk_start, |last_end| {
                    chunk_start.max(last_end as f64)
                });
                // Drop the samples that belong to the previous segment.
                let skip = ((start - chunk_start) / MS_PER_SAMPLE).round() as usize;
                let pcm = if skip >= chunk.len() {
                    Vec::new()
                } else {
                    chunk[skip.min(chunk.len())..].to_vec()
                };
                self.open = Some(OpenSegment {
                    start_ms: to_ms(start),
                    end_ms: to_ms(chunk_end),
                    pcm,
                });
            }
        }

        // Safety limit only (rule 5): close mid-speech when a segment grows
        // beyond the configured maximum latency.
        if let Some(max_ms) = self.options.max_segment_ms {
            let over_limit = self
                .open
                .as_ref()
                .is_some_and(|open| open.end_ms - open.start_ms >= max_ms);
            if over_limit {
                if let Some(open) = self.open.take() {
                    self.last_end_ms = Some(open.end_ms);
                    ready.push(ReadySegment {
                        track_id: self.track_id,
                        start_ms: open.start_ms,
                        end_ms: open.end_ms,
                        chapter_boundary: false,
                        pcm: open.pcm,
                    });
                }
            }
        }
    }

    fn on_noise(&mut self, ready: &mut Vec<ReadySegment>) {
        // VAD-filtered silence still advances the cursor: the capture
        // timeline must never collapse.
        let frame_ms = self.frame_samples as f64 * MS_PER_SAMPLE;
        self.cursor_ms += frame_ms;
        self.silence_ms += frame_ms;

        // Rule 4: close only after sustained non-speech beyond the endpoint
        // boundary. Exactly one close per pause.
        if self.silence_ms >= self.options.endpoint_silence_ms as f64 {
            if let Some(open) = self.open.take() {
                self.last_end_ms = Some(open.end_ms);
                ready.push(ReadySegment {
                    track_id: self.track_id,
                    start_ms: open.start_ms,
                    end_ms: open.end_ms,
                    chapter_boundary: false,
                    pcm: open.pcm,
                });
            }
        }

        // Rule 7: one chapter marker per sustained pause, stamped at the
        // moment the pause became a chapter pause.
        if let Some(chapter_ms) = self.options.chapter_silence_ms {
            if !self.chapter_fired && self.silence_ms >= chapter_ms as f64 {
                self.chapter_fired = true;
                let now = to_ms(self.cursor_ms);
                ready.push(ReadySegment {
                    track_id: self.track_id,
                    start_ms: now,
                    end_ms: now,
                    chapter_boundary: true,
                    pcm: Vec::new(),
                });
            }
        }
    }
}

/// A running external-audio session: per-track segmentation plus a global
/// FIFO scheduler around a single ASR engine.
///
/// `submit_frame` backpressures the capture thread (never drops audio) and
/// must therefore not be called from the async runtime. Dropping the session
/// closes the pipeline; [`ExternalAudioSession::stop`] additionally waits
/// until every pending segment has been transcribed and delivered.
pub struct ExternalAudioSession {
    session_id: SessionId,
    input_tx: mpsc::Sender<ExternalAudioFrame>,
    ingest: JoinHandle<()>,
    scheduler: JoinHandle<()>,
}

impl ExternalAudioSession {
    /// Start a session. One VAD detector is created per track up front so a
    /// broken backend fails fast instead of dropping frames later.
    pub fn start(
        options: SessionOptions,
        tracks: &[TrackId],
        vad_factory: VadFactory,
        transcriber: SegmentTranscriber,
        post_processor: Option<PostProcessor>,
        event_tx: mpsc::Sender<SessionEvent>,
    ) -> Result<Self> {
        let session_id = next_session_id();
        let (input_tx, input_rx) = mpsc::channel(FRAME_CHANNEL_CAPACITY);
        let (segment_tx, segment_rx) = mpsc::channel(SEGMENT_CHANNEL_CAPACITY);

        let segmenters = tracks
            .iter()
            .map(|&track_id| {
                let vad = (vad_factory)()?;
                Ok(TrackSegmenter::new(session_id, track_id, &options, vad))
            })
            .collect::<Result<Vec<_>>>()?;

        let ingest = tokio::spawn(ingest_loop(input_rx, segment_tx, segmenters));
        let scheduler = tokio::spawn(scheduler_loop(
            session_id,
            segment_rx,
            transcriber,
            post_processor,
            event_tx,
        ));
        Ok(Self {
            session_id,
            input_tx,
            ingest,
            scheduler,
        })
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Submit one raw capture frame. Backpressures (blocks) when the
    /// pipeline is saturated — call from a dedicated capture thread, never
    /// from the async runtime.
    pub fn submit_frame(&self, frame: ExternalAudioFrame) -> Result<()> {
        Ok(self.input_tx.blocking_send(frame)?)
    }

    /// Clone of the frame input channel. Async callers pump frames with
    /// `send(frame).await` on this sender instead of the blocking
    /// [`ExternalAudioSession::submit_frame`], which must never run on the
    /// async runtime.
    pub fn input_sender(&self) -> mpsc::Sender<ExternalAudioFrame> {
        self.input_tx.clone()
    }

    /// Stop the session: flush open segments, then wait until every pending
    /// final has gone through ASR and been delivered as an event.
    pub async fn stop(self) {
        // Closing the input makes the ingest task flush and drop the
        // segment channel, which lets the scheduler drain and exit.
        drop(self.input_tx);
        let _ = self.ingest.await;
        let _ = self.scheduler.await;
    }
}

async fn ingest_loop(
    mut input_rx: mpsc::Receiver<ExternalAudioFrame>,
    segment_tx: mpsc::Sender<ReadySegment>,
    mut segmenters: Vec<TrackSegmenter>,
) {
    while let Some(frame) = input_rx.recv().await {
        let Some(segmenter) = segmenters
            .iter_mut()
            .find(|segmenter| segmenter.track_id() == frame.track_id)
        else {
            debug!("no segmenter for track {:?}", frame.track_id);
            continue;
        };
        let ready = match segmenter.push(&frame) {
            Ok(ready) => ready,
            Err(err) => {
                warn!("VAD failed on track {:?}: {err}", frame.track_id);
                continue;
            }
        };
        for segment in ready {
            if segment_tx.send(segment).await.is_err() {
                return; // Scheduler gone; session is shutting down.
            }
        }
    }
    // Input closed: flush partial segments, then release the channel.
    for segmenter in &mut segmenters {
        let flushed = segmenter.flush();
        for segment in flushed {
            let _ = segment_tx.send(segment).await;
        }
    }
}

async fn scheduler_loop(
    session_id: SessionId,
    mut segment_rx: mpsc::Receiver<ReadySegment>,
    transcriber: SegmentTranscriber,
    post_processor: Option<PostProcessor>,
    event_tx: mpsc::Sender<SessionEvent>,
) {
    use futures_util::stream::FuturesUnordered;
    use futures_util::StreamExt;
    use std::pin::Pin;

    type Seq = u64;
    type PinnedEvent = Pin<Box<dyn std::future::Future<Output = (Seq, SessionEvent)> + Send>>;

    // Parallel segment scheduler (fixes the "40 s first word" latency report):
    //
    // Each `ReadySegment` is immediately spawned onto Tokio's blocking pool
    // so non-streaming ASR runs concurrently across segments. A `seq` counter
    // (assigned at ingest-receive time, capture order) is attached to every
    // future. Finished results are buffered in a BTreeMap and delivered in
    // strict input order via the `next_to_deliver` sliding window, so the
    // display/storage side never sees a later segment appear before an
    // earlier one even if segment N+1 happens to transcribe faster than N.
    //
    // Without this change, segments were executed serially (strict FIFO),
    // meaning segment 2's ASR only started after segment 1 was completely
    // done. Combined with the previous 30 s hard segment cap and a 10 s
    // per-segment ASR cost, users saw their first word after ~40 s.
    let mut seq: Seq = 0;
    let mut next_to_deliver: Seq = 0;
    let mut pending: BTreeMap<Seq, SessionEvent> = BTreeMap::new();
    let mut in_flight: FuturesUnordered<PinnedEvent> = FuturesUnordered::new();

    loop {
        tokio::select! {
            biased;

            // Drain any already-finished segment work before waiting for new
            // input, so we keep the ordered output window moving forward even
            // during bursts of ingest.
            Some((done_seq, event)) = in_flight.next(), if !in_flight.is_empty() => {
                pending.insert(done_seq, event);
            }

            maybe_segment = segment_rx.recv() => {
                let Some(segment) = maybe_segment else {
                    // Input closed; flush remaining in-flight and pending.
                    break;
                };
                let this_seq = seq;
                seq = seq.wrapping_add(1);
                let transcriber = transcriber.clone();
                let post_processor = post_processor.clone();
                in_flight.push(Box::pin(async move {
                    let event = run_segment(session_id, segment, &transcriber, &post_processor).await;
                    (this_seq, event)
                }));
            }
        }

        while let Some(event) = pending.remove(&next_to_deliver) {
            if event_tx.send(event).await.is_err() {
                // Listener gone (session torn down); nothing more to do.
                return;
            }
            next_to_deliver = next_to_deliver.wrapping_add(1);
        }
    }

    // Flush tail: keep pulling finished futures out of `in_flight`, deliver
    // them in capture order, then exit. The ordered delivery invariant is
    // preserved by the same output window above.
    while let Some((done_seq, event)) = in_flight.next().await {
        pending.insert(done_seq, event);
        while let Some(event) = pending.remove(&next_to_deliver) {
            if event_tx.send(event).await.is_err() {
                return;
            }
            next_to_deliver = next_to_deliver.wrapping_add(1);
        }
    }
}

async fn run_segment(
    session_id: SessionId,
    segment: ReadySegment,
    transcriber: &SegmentTranscriber,
    post_processor: &Option<PostProcessor>,
) -> SessionEvent {
    if segment.chapter_boundary {
        return SessionEvent::Transcript(TranscriptSegment {
            session_id,
            track_id: segment.track_id,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            text: String::new(),
            is_final: false,
            chapter_boundary: true,
        });
    }

    // Blocking ASR off the async thread. Engine serialization is guaranteed
    // by this single loop (plus the manager's own engine mutex).
    let pcm_for_asr = segment.pcm.clone();
    let transcriber = transcriber.clone();
    let outcome = tokio::task::spawn_blocking(move || transcriber(pcm_for_asr)).await;

    match outcome {
        Ok(Ok(text)) => {
            let text = match post_processor {
                Some(post_process) => match post_process(text.clone()).await {
                    Ok(processed) => processed,
                    Err(err) => {
                        warn!("post-processing failed, keeping raw text: {err}");
                        text
                    }
                },
                None => text,
            };
            SessionEvent::Transcript(TranscriptSegment {
                session_id,
                track_id: segment.track_id,
                start_ms: segment.start_ms,
                end_ms: segment.end_ms,
                text,
                is_final: true,
                chapter_boundary: false,
            })
        }
        Ok(Err(err)) => SessionEvent::Failed(FailedSegment {
            session_id,
            track_id: segment.track_id,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            pcm: segment.pcm,
            retryable: err.retryable,
            error: err.message,
        }),
        Err(err) => SessionEvent::Failed(FailedSegment {
            session_id,
            track_id: segment.track_id,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            pcm: segment.pcm,
            retryable: true,
            error: err.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const FRAME_MS: u64 = 30;
    const FRAME_SAMPLES: usize = 480; // 30 ms at 16 kHz

    /// Inner VAD replaying a scripted voice/no-voice sequence, one entry per
    /// 480-sample frame. Beyond the script it repeats `default_voice`.
    struct ScriptedVad {
        script: VecDeque<bool>,
        default_voice: bool,
        frame_samples: usize,
    }

    impl ScriptedVad {
        fn new(script: &[bool]) -> Self {
            Self {
                script: script.iter().copied().collect(),
                default_voice: false,
                frame_samples: FRAME_SAMPLES,
            }
        }

        /// Every frame voiced, forever (resampling and session tests).
        fn always_voice() -> Self {
            Self {
                script: VecDeque::new(),
                default_voice: true,
                frame_samples: FRAME_SAMPLES,
            }
        }
    }

    impl VoiceActivityDetector for ScriptedVad {
        fn push_frame<'a>(&'a mut self, frame: &'a [f32]) -> Result<VadFrame<'a>> {
            let voice = self.script.pop_front().unwrap_or(self.default_voice);
            Ok(if voice {
                VadFrame::Speech(frame)
            } else {
                VadFrame::Noise
            })
        }

        fn frame_samples(&self) -> usize {
            self.frame_samples
        }
    }

    fn voice(n: usize) -> impl Iterator<Item = bool> {
        std::iter::repeat(true).take(n)
    }

    fn noise(n: usize) -> impl Iterator<Item = bool> {
        std::iter::repeat(false).take(n)
    }

    fn options(chapter_silence_ms: Option<u64>) -> SessionOptions {
        SessionOptions {
            endpoint_silence_ms: 450,
            chapter_silence_ms,
            max_segment_ms: None,
        }
    }

    /// One 30 ms mono 16 kHz capture frame starting at `index * 30 ms`.
    fn frame(session_id: SessionId, track_id: TrackId, index: u64) -> ExternalAudioFrame {
        ExternalAudioFrame {
            session_id,
            track_id,
            capture_start_ms: index * FRAME_MS,
            sample_rate: 16000,
            channels: 1,
            pcm: vec![0.1; FRAME_SAMPLES],
        }
    }

    #[test]
    fn prefill_in_start_hangover_in_final_one_close_one_chapter() {
        // Brief silence, one utterance, then a >2 s pause: exactly one
        // endpoint close and exactly one chapter marker must come out.
        let script: Vec<bool> = noise(5).chain(voice(10)).chain(noise(100)).collect();
        let mut segmenter = TrackSegmenter::new(
            1,
            TrackId::Mic,
            &options(Some(2000)),
            Box::new(ScriptedVad::new(&script)),
        );

        let mut ready = Vec::new();
        for index in 0u64..115 {
            ready.append(&mut segmenter.push(&frame(1, TrackId::Mic, index)).unwrap());
        }

        assert_eq!(ready.len(), 2, "one final and one marker, nothing else");

        // Inner speech spans frames 6-15 (150-450 ms). The 450 ms prefill
        // pulls the start to the first frame; the 450 ms hangover extends
        // the end by 450 ms.
        let segment = &ready[0];
        assert!(!segment.chapter_boundary);
        assert_eq!(segment.start_ms, 0, "prefill lands in the segment start");
        assert_eq!(segment.end_ms, 900, "hangover lands in the segment final");
        assert_eq!(segment.pcm.len(), 14400, "900 ms of mono 16 kHz audio");

        // The pause closes at 450 ms of silence; the chapter fires once the
        // pause reaches 2000 ms, then never again within the same pause.
        let marker = &ready[1];
        assert!(marker.chapter_boundary);
        assert_eq!(marker.start_ms, 2910);
        assert_eq!(marker.end_ms, 2910);
        assert!(marker.pcm.is_empty());

        assert!(segmenter.flush().is_empty(), "nothing left open");
    }

    #[test]
    fn long_pause_closes_exactly_once_and_keeps_the_gap() {
        // Two utterances separated by a >1 s pause. The pause must produce
        // exactly one close (no duplicates, no timeline collapse).
        let script: Vec<bool> = voice(10)
            .chain(noise(40))
            .chain(voice(10))
            .chain(noise(40))
            .collect();
        let mut segmenter = TrackSegmenter::new(
            2,
            TrackId::Loopback,
            &options(None),
            Box::new(ScriptedVad::new(&script)),
        );

        let mut ready = Vec::new();
        for index in 0u64..100 {
            ready.append(&mut segmenter.push(&frame(2, TrackId::Loopback, index)).unwrap());
        }

        assert_eq!(ready.len(), 2, "one close per pause");
        assert_eq!(
            (ready[0].start_ms, ready[0].end_ms),
            (0, 750),
            "first utterance with prefill and hangover"
        );
        assert_eq!(
            (ready[1].start_ms, ready[1].end_ms),
            (1080, 2250),
            "second utterance keeps the real capture gap"
        );
        assert!(ready[1].start_ms >= ready[0].end_ms, "never overlaps");
        assert!(!ready[0].chapter_boundary && !ready[1].chapter_boundary);
        assert!(segmenter.flush().is_empty());
    }

    #[test]
    fn resamples_48k_stereo_and_keeps_capture_timeline() {
        // Loopback devices deliver 48 kHz stereo; ~1 s of it must survive
        // downmix + resampling with its capture-timeline duration intact.
        let mut segmenter = TrackSegmenter::new(
            7,
            TrackId::Loopback,
            &options(None),
            Box::new(ScriptedVad::always_voice()),
        );

        for index in 0u64..34 {
            let frame = ExternalAudioFrame {
                session_id: 7,
                track_id: TrackId::Loopback,
                capture_start_ms: index * 30,
                sample_rate: 48000,
                channels: 2,
                pcm: vec![0.2; 1440 * 2],
            };
            segmenter.push(&frame).unwrap();
        }

        // Speech never stops, so only the stop-flush closes the segment.
        let ready = segmenter.flush();
        assert_eq!(ready.len(), 1);
        let segment = &ready[0];
        assert_eq!(segment.start_ms, 0);
        let duration_ms = segment.end_ms - segment.start_ms;
        assert!(
            (990..=1080).contains(&duration_ms),
            "capture-timeline duration must survive resampling, got {duration_ms} ms"
        );
        let expected_samples = duration_ms as f64 / 1000.0 * 16000.0;
        assert!(
            (segment.pcm.len() as f64 - expected_samples).abs() < 960.0,
            "PCM must be 16 kHz mono, got {} samples for {duration_ms} ms",
            segment.pcm.len()
        );
    }

    #[tokio::test]
    async fn scheduler_is_fifo_across_tracks() {
        let (event_tx, mut event_rx) = mpsc::channel(64);
        let script: Vec<bool> = voice(2).chain(noise(28)).collect();
        let session = ExternalAudioSession::start(
            options(None),
            &[TrackId::Mic, TrackId::Loopback],
            Arc::new(move || {
                Ok(Box::new(ScriptedVad::new(&script)) as Box<dyn VoiceActivityDetector>)
            }),
            // Simulate a busy engine: segments must queue, never drop, and
            // still come out in capture order.
            Arc::new(|_| {
                std::thread::sleep(Duration::from_millis(10));
                Ok("ok".to_string())
            }),
            None,
            event_tx,
        )
        .unwrap();

        // blocking_send must never run on the async runtime; use a thread.
        let session_id = session.session_id();
        let producer = {
            let input_tx = session.input_tx.clone();
            std::thread::spawn(move || {
                for index in 0u64..30 {
                    for &track in &[TrackId::Mic, TrackId::Loopback] {
                        input_tx
                            .blocking_send(frame(session_id, track, index))
                            .unwrap();
                    }
                }
            })
        };
        producer.join().unwrap();

        session.stop().await;

        let mut finals = Vec::new();
        while let Some(event) = event_rx.recv().await {
            match event {
                SessionEvent::Transcript(segment) if segment.is_final => finals.push(segment),
                other => panic!("unexpected event: {other:?}"),
            }
        }

        assert_eq!(finals.len(), 2, "one closed segment per track");
        // Frames interleave mic/loopback at identical indexes, so both
        // segmenters see identical timelines; mic's close is queued first.
        assert_eq!(finals[0].track_id, TrackId::Mic);
        assert_eq!(finals[1].track_id, TrackId::Loopback);
        for segment in &finals {
            // Capture-timeline stamps, unaffected by the busy ASR engine.
            assert_eq!((segment.start_ms, segment.end_ms), (0, 510));
        }
    }

    #[tokio::test]
    async fn failed_asr_preserves_audio_and_flags_retryability() {
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let script: Vec<bool> = voice(2).chain(noise(28)).collect();
        let session = ExternalAudioSession::start(
            options(None),
            &[TrackId::Mic],
            Arc::new(move || {
                Ok(Box::new(ScriptedVad::new(&script)) as Box<dyn VoiceActivityDetector>)
            }),
            Arc::new(|_pcm| {
                Err(TranscribeError {
                    message: "engine offline".to_string(),
                    retryable: false,
                })
            }),
            None,
            event_tx,
        )
        .unwrap();

        let session_id = session.session_id();
        let producer = {
            let input_tx = session.input_tx.clone();
            std::thread::spawn(move || {
                for index in 0u64..30 {
                    input_tx
                        .blocking_send(frame(session_id, TrackId::Mic, index))
                        .unwrap();
                }
            })
        };
        producer.join().unwrap();
        session.stop().await;

        let mut events = Vec::new();
        while let Some(event) = event_rx.recv().await {
            events.push(event);
        }

        assert_eq!(events.len(), 1);
        let SessionEvent::Failed(failed) = events.pop().unwrap() else {
            panic!("expected a failed segment");
        };
        assert_eq!(failed.track_id, TrackId::Mic);
        assert_eq!((failed.start_ms, failed.end_ms), (0, 510));
        assert_eq!(failed.pcm.len(), 8160, "510 ms of audio is never lost");
        assert!(!failed.retryable);
        assert_eq!(failed.error, "engine offline");
    }

    #[tokio::test]
    async fn stop_flushes_the_open_segment() {
        let (event_tx, mut event_rx) = mpsc::channel(8);
        let session = ExternalAudioSession::start(
            options(None),
            &[TrackId::Loopback],
            Arc::new(|| Ok(Box::new(ScriptedVad::always_voice()) as Box<dyn VoiceActivityDetector>)),
            Arc::new(|_| Ok("done".to_string())),
            None,
            event_tx,
        )
        .unwrap();

        let session_id = session.session_id();
        let producer = {
            let input_tx = session.input_tx.clone();
            std::thread::spawn(move || {
                for index in 0u64..10 {
                    input_tx
                        .blocking_send(frame(session_id, TrackId::Loopback, index))
                        .unwrap();
                }
            })
        };
        producer.join().unwrap();

        // Speech never pauses, so only the stop-flush can close the segment.
        session.stop().await;

        let mut events = Vec::new();
        while let Some(event) = event_rx.recv().await {
            events.push(event);
        }
        assert_eq!(events.len(), 1);
        let SessionEvent::Transcript(segment) = events.pop().unwrap() else {
            panic!("expected a transcript");
        };
        assert!(segment.is_final && !segment.chapter_boundary);
        assert_eq!((segment.start_ms, segment.end_ms), (0, 300));
        assert_eq!(segment.text, "done");
    }
}