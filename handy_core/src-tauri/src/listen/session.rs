// Session lifecycle for kiword Listen (design §3.2).
//
// The state machine owns the lifecycle
// `Idle -> Recording -> Paused -> Finalizing -> Done` and wires the platform
// capture engine to Handy's generic `ExternalAudioSession`: raw frames from
// each active track are pumped into the pipeline, which owns resampling,
// VAD, endpointing and the single-engine FIFO transcription schedule; final
// segments funnel into one collector buffer that the storage layer (task
// 3.1) persists.
//
// Shortcut discipline (FR-6/P6): entering `Recording` suspends Handy's
// native dictation shortcuts; every exit path resumes them. Both helpers are
// idempotent (see shortcut/mod.rs), so resuming on cancel/error paths is
// safe.

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chrono::{Local, Utc};
use tauri::{AppHandle, Manager};
use tauri_specta::Event;
use tokio::sync::{mpsc, Mutex as AsyncMutex, watch};

use crate::actions::process_transcription_output;
use crate::adapters::{AudioCaptureEngine, AudioChunk, MeetingObserver, SpeakerEvent, SpeakerSignal};
use crate::audio_toolkit::audio::{
    next_session_id, ExternalAudioFrame, ExternalAudioSession, PostProcessor, SegmentTranscriber,
    SessionId, SessionEvent as PipelineEvent, SessionOptions, TrackId, TranscribeError,
    TranscriptSegment, VadFactory,
};
use crate::managers::audio::create_vad_detector;
use crate::managers::transcription::{
    join_segment_texts, StreamCommittedLine, StreamRouter, TranscriptionManager,
};
use crate::settings::{get_settings, SpeakerAttributionMode};

use super::audio_recorder::{self, AudioRecorder};
use super::correction_queue::{CorrectionQueue, SealedParagraph};
use super::mixer::{MixerTapFrame, TAP_CHANNEL_FRAMES, TrackMixer};
use super::side_tap::{Side, SideTap};
use super::speaker::{self, SIDE_MARGIN_MS, FarEndActivity, SpeakerTimeline};
use super::storage::{AudioRecording, SegmentInput, StorageManager};
use super::voice::identity::{
    dominant_side, log_shadow_line, CampplusEmbedder, IdentityConfig, LineRequest, ProbeRequest,
    SpeakerIdentity, LINE_TIMEOUT,
};
use super::voice::profiles;
use super::voice::window::{LINE_PRE_MARGIN_MS, LINE_POST_MARGIN_MS};

mod auto_names;
mod paragraph;
mod voice_rows;
use paragraph::{ParagraphBreaker, SpeakerKey};
use voice_rows::{CollectorRetry, VoiceRows};

/// Blocking model-availability gate run by `start_with` before any capture
/// starts (design D3). `Err` aborts the session start cleanly. Production
/// wires [`TranscriptionManager::ensure_model_loaded`]; tests inject fakes.
type ModelGate = Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>;

/// Audio channel capacity per track. Absorbs capture bursts while the frame
/// pump drains it; capture workers use `blocking_send`, so a full channel
/// applies backpressure instead of dropping audio.
const TRACK_CHANNEL_CAPACITY: usize = 512;

/// Period of the dual-track mixer's diagnostics log line.
const MIXER_STATS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// Pipeline event channel capacity between the session's scheduler and the
/// collector (one final segment per item; hours-long sessions stay far below
/// this bound).
const SEGMENT_CHANNEL_CAPACITY: usize = 64;

/// UIA speaker event channel capacity; speaking state changes are rare
/// (a handful per minute), so this is already generous.
const SPEAKER_EVENT_CHANNEL_CAPACITY: usize = 64;

/// How often the live talker label is re-evaluated between UIA events: the
/// far-end side of the voice changes without any event.
const LIVE_LABEL_TICK: Duration = Duration::from_millis(250);

/// How often the collector re-scores the unnamed voice clusters against the UIA mic state.
const AUTO_NAME_TICK: Duration = Duration::from_secs(10);

/// How much audio the UIA-evidence auto-naming waits out before scoring starts. With only
/// one or two voices known, a shared room account looks like a unique name and would be
/// bound just to be revoked when the next voice appears; a short wait lets a few voices
/// arrive first. Profile matching ignores this gate (D5), so a known voice is named from
/// the first tick, and the final pass at stop does not wait either.
const AUTO_NAME_WARMUP_MS: u64 = 30_000;

/// Per-line attribution wait for an offline Import. Decoding runs far faster
/// than realtime, so waiting only the live `LINE_TIMEOUT` (400 ms) would let
/// the collector write rows before the engine answers and let its embedding
/// backlog grow into the shed threshold, dropping labels the same audio would
/// keep live. Wait long enough to always collect the engine's intended label
/// (mirrors `listen/replay.rs`); a line the engine cannot label answers
/// immediately, so this only bounds the slow path.
const IMPORT_LINE_WAIT: Duration = Duration::from_secs(30);

/// How long the collector blocks on a line's label before writing an
/// unattributed row: the interactive budget for a live session, the long
/// offline wait for a faster-than-realtime Import.
fn line_wait_for(import_feed: bool) -> Duration {
    if import_feed {
        IMPORT_LINE_WAIT
    } else {
        LINE_TIMEOUT
    }
}

/// Timestamp fallback title, formatted from the row's `started_at` so the
/// title and the stored timestamp can never drift across a minute boundary.
fn timestamp_title(started_at_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(started_at_ms)
        .map(|utc| utc.with_timezone(&Local))
        .unwrap_or_else(Local::now)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// A Meeting session takes the subject captured from its target app's
/// window when one is available; every other mode (and an absent or blank
/// subject) falls back to the timestamp title. `lookup` is injected so
/// tests never touch the global meeting monitor.
fn resolve_session_title(
    mode: SessionMode,
    process_id: Option<u32>,
    started_at_ms: i64,
    lookup: impl FnOnce(u32) -> Option<String>,
) -> String {
    if mode == SessionMode::Meeting {
        if let Some(pid) = process_id {
            if let Some(title) = lookup(pid) {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    timestamp_title(started_at_ms)
}

/// Production lookup: the Windows monitor's confirmed subject for the
/// picked process.
#[cfg(not(test))]
fn session_title_lookup(process_id: u32) -> Option<String> {
    crate::adapters::meeting_detection::current_title(process_id)
}

/// Tests inject titles through `resolve_session_title`, so the shared
/// `start_with` path never enumerates real windows or locks the monitor.
#[cfg(test)]
fn session_title_lookup(_process_id: u32) -> Option<String> {
    None
}

/// Sustained non-speech that closes an open segment (natural turn-taking
/// pause). Tuned down from 800 ms so caption latency stays below a few
/// seconds even for monologue lectures/podcasts where silence pauses
/// tend to be short. Matches the smoothed VAD offline hangover tail so
/// a segment closes as soon as the endpointer can commit to silence
/// (reduces cases where we fall back to the hard max-segment cut below).
const ENDPOINT_SILENCE_MS: u64 = 450;

/// Lecture chapter break (FR-8/design §5.1): at least 2000 ms of continuous
/// silence starts the next chapter.
const LECTURE_CHAPTER_SILENCE_MS: u64 = 2000;

/// Hard latency ceiling for a single non-streaming segment. Tuned DOWN from
/// 30 s to 12 s:
///
/// * Before: monologue content (lectures / looping podcasts / continuous
///   dictation) almost never produced 800 ms of VAD-classified silence,
///   so every segment was 30 s long. A slow non-streaming model then added
///   another 8–12 s of ASR + post-processing, producing the ~40 s
///   first-word latency reported by users.
/// * After: the endpointer still prefers a natural silence boundary when it
///   sees one (rule 4 in TrackSegmenter::on_noise); 12 s is ONLY the forced
///   mid-speech safety cut that prevents a single segment from growing past
///   a human-readable caption length and caps the per-segment ASR queue time.
const MAX_SEGMENT_MS: u64 = 12_000;

pub(crate) const FAR_SOFT_CAP: usize = 8;

/// Reason tokens carried by `ListenSpeakerAttributionEvent` (spec 运行模式与
/// 自动退回); the UI maps them to localized notice text.
const ATTRIBUTION_MODEL_REASON: &str = "model_unavailable";
const ATTRIBUTION_BACKLOG_REASON: &str = "embedding_backlog";

/// Upper bound on how long app exit waits for a live session to finalize.
/// A normal finalize settles within about a second (the stream worker runs
/// several times faster than real time); the margin covers a short decode
/// backlog or post-processing of the last lines, while a stuck drain still
/// cannot keep a quitting app alive. A timed-out meeting stays in progress.
const EXIT_FINALIZE_TIMEOUT: Duration = Duration::from_secs(10);

/// Poll period while app exit waits for a stop that is already draining.
const EXIT_STOP_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Idle,
    Recording,
    Paused,
    Finalizing,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum SessionMode {
    Meeting,
    Lecture,
    Dictation,
    /// Offline import of a local audio file: the decoded file is fed as a
    /// single far-side (loopback) track through the same pipeline a Meeting
    /// uses, so voice clustering yields `Speaker N` with no live capture.
    Import,
}

impl SessionMode {
    /// Storage string for the `meetings.mode` column (same lowercase
    /// rendering the frontend sees through serde).
    pub fn as_str(self) -> &'static str {
        match self {
            SessionMode::Meeting => "meeting",
            SessionMode::Lecture => "lecture",
            SessionMode::Dictation => "dictation",
            SessionMode::Import => "import",
        }
    }
}

/// Live transcript segment broadcast while a session records; the
/// Meeting/Lecture UI shows these as they are recognized. Timestamps are
/// absolute wall-clock epoch ms (the meeting's `started_at` plus the capture
/// offset), matching what is persisted, so UIs render a real clock time.
#[derive(
    Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event,
)]
pub struct ListenTranscriptEvent {
    pub meeting_id: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// Stable row id the caption is bound to (design decision 2), so the
    /// UI can match later `ListenSegmentUpdated` replacements to this
    /// caption. Absent for paths that have not persisted the row yet;
    /// omitted on the wire for event compatibility with older frontends.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub segment_id: Option<i64>,
}

/// A committed correction replaced one segment's text (design decision 2).
/// The UI replaces the stored caption by `segment_id`; the payload is the
/// final stored text, so duplicate deliveries are idempotent. If the
/// meeting is reopened the UI must re-read from the database, which is
/// the single source of truth — there is no original-text copy.
#[derive(
    Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event,
)]
pub struct ListenSegmentUpdated {
    pub meeting_id: i64,
    pub segment_id: i64,
    pub text: String,
}

/// Segment transcription failure broadcast (design D4); the Meeting/Lecture
/// UI shows the latest failure as an inline error strip instead of silence.
#[derive(
    Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event,
)]
pub struct ListenTranscriptFailed {
    pub meeting_id: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub error: String,
}

/// Live "who is talking right now" broadcast (FR-5 live view). Speaker
/// attribution is decoupled from the transcript timeline, so the overlay
/// tracks this event to label the live talker instead of receiving
/// per-caption speaker stamps from the pipeline.
#[derive(
    Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event,
)]
pub struct ListenSpeakerActiveEvent {
    /// Live talker under the same rules as the persisted attribution (see
    /// `speaker::live_speaker`); `None` when nobody is backed — the UI hides
    /// the label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

/// Live mic-gate broadcast: whether the mic track is being dropped from the
/// mix right now (meeting self-mute auto-suspension or a manual toggle).
/// The status overlay mirrors this as the 🟢/🟡 mic badge.
#[derive(
    Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event,
)]
pub struct ListenMicGateEvent {
    /// True while mic audio is dropped at the mix entry (recording paused).
    pub gated: bool,
    /// True when `gated` was triggered by meeting self-mute detection;
    /// false for manual user toggles.
    pub auto_suspended: bool,
}

/// Speaker-attribution availability broadcast (spec 运行模式与自动退回). Sent
/// on a change only, so the UI can show one notice while audio-based
/// attribution is off and hide it once it recovers. Attribution falls back
/// to the `off` behaviour while the bundled model is missing or fails its
/// self-check (`active: false`, reason `"model_unavailable"`) or while the
/// embedding queue backs up past 5 s (reason `"embedding_backlog"`); clearing
/// the backlog restores it (`active: true`).
#[derive(
    Clone, Debug, serde::Serialize, serde::Deserialize, specta::Type, tauri_specta::Event,
)]
pub struct ListenSpeakerAttributionEvent {
    /// True while audio-based attribution runs; false while it is off.
    pub active: bool,
    /// Stable token for why attribution is off; `None` when `active` is true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Shared mic-gate state of one session: `closed` drops mic chunks at the
/// mixer entry (the mixer's stall grace + re-anchor treat the gap like a
/// normal track stall); `auto` marks a closure triggered by the meeting
/// app's self-tile mute detection, as opposed to a manual user toggle.
#[derive(Debug, Default)]
pub struct MicGate {
    closed: AtomicBool,
    auto: AtomicBool,
}

impl MicGate {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    fn is_auto(&self) -> bool {
        self.auto.load(Ordering::Relaxed)
    }

    fn set(&self, closed: bool, auto: bool) {
        self.closed.store(closed, Ordering::Relaxed);
        self.auto.store(auto, Ordering::Relaxed);
    }
}

/// Lifecycle events driving the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEvent {
    Start,
    Pause,
    Resume,
    Stop,
    Finish,
    Cancel,
}

/// Pure state transition table; `None` marks an illegal transition.
#[allow(dead_code)] // exercised by the tests below; storage gating lands in 2.7
pub fn next_state(current: SessionState, event: SessionEvent) -> Option<SessionState> {
    use SessionEvent::{Cancel, Finish, Pause, Resume, Start, Stop};
    use SessionState::{Done, Finalizing, Idle, Paused, Recording};
    match (current, event) {
        (Idle, Start) | (Done, Start) => Some(Recording),
        (Recording, Pause) => Some(Paused),
        (Paused, Resume) => Some(Recording),
        (Recording, Stop) | (Paused, Stop) => Some(Finalizing),
        (Finalizing, Finish) => Some(Done),
        (Recording, Cancel) | (Paused, Cancel) | (Finalizing, Cancel) => Some(Idle),
        _ => None,
    }
}

/// One buffered final segment with Listen-side chapter annotation applied
/// (the generic pipeline knows nothing about chapters).
#[derive(Debug, Clone)]
pub struct SessionSegment {
    /// Capture track the segment came from; same-speaker merges never cross
    /// tracks so a mic/loopback attribution ambiguity cannot interleave text.
    pub track_id: TrackId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub chapter_title: Option<String>,
}

/// The audio/transcription source of one live session. Both variants expose the
/// same teardown so `stop`/`cancel` stay source-agnostic; only where the capture
/// frames go and where the text comes from differ.
enum SessionPipeline {
    /// VAD-segmented batch path (models without streaming support): capture
    /// frames enter the pipeline and final segments come out.
    Segmented(ExternalAudioSession),
    /// Live streaming path: the mixed 16 kHz mono stream goes to the shared
    /// stream worker and its committed lines are bridged into the same
    /// pipeline event channel, so persistence is identical on both paths.
    Streaming(Arc<TranscriptionManager>),
}

impl SessionPipeline {
    /// Flush and tear the source down. The segmented path drains its open
    /// segment and FIFO queue; the streaming path finalizes the live stream so
    /// the worker emits its last committed line and returns the engine.
    async fn stop(self) {
        match self {
            Self::Segmented(session) => session.stop().await,
            Self::Streaming(tm) => {
                if let Err(e) = tm.finalize_stream() {
                    log::warn!("listen stream finalize failed: {e:#}");
                }
            }
        }
    }

    /// Abandon the source: the segmented path just stops (its output is
    /// discarded by the caller), the streaming path cancels the live worker so
    /// it releases the engine immediately instead of waiting for finalize.
    async fn cancel(self) {
        match self {
            Self::Segmented(session) => session.stop().await,
            Self::Streaming(tm) => tm.cancel_stream(),
        }
    }
}

/// One live session.
struct ActiveSession {
    /// Database id of the active meeting row (FR-1): created right after
    /// capture and pipeline startup succeeded, before `Recording` is
    /// emitted, so the MCP server can find the meeting in progress.
    meeting_id: i64,
    mode: SessionMode,
    state: SessionState,
    /// Wall-clock start (epoch ms): becomes the meeting's `started_at` and
    /// the base for rebasing relative capture timestamps on persist (P1).
    started_at: i64,
    /// Target process of the loopback track (Meeting/Lecture); kept so
    /// `resume` can restart the same capture source (FR-3/task 2.1).
    process_id: Option<u32>,
    capture_source: Option<super::processes::CaptureProcess>,
    overlay_visible: bool,
    mic_unavailable: bool,
    segments: Arc<AsyncMutex<CollectorRetry>>,
    /// Owns the audio/transcription source; `stop` takes it out and drains it
    /// (flush the open segment, then the FIFO queue) before persisting. Kept
    /// alive across `pause` so accepted audio finishes processing and `resume`
    /// can reattach pumps via `input_sender()`.
    pipeline: Option<SessionPipeline>,
    /// Keeps the pipeline event channel open for the session's whole life.
    /// `stop` takes and drops it once the source and bridge are torn down, so
    /// the collector drains and exits exactly then (a replaced streaming
    /// bridge must not be able to end the collector early).
    pipeline_tx: Option<mpsc::Sender<PipelineEvent>>,
    /// Bridges committed streaming lines into the pipeline channel; `stop`
    /// awaits it after finalize so the last line lands, `cancel` aborts it.
    /// `None` on the segmented path.
    bridge: Option<tokio::task::JoinHandle<()>>,
    /// Kept so `resume` can rebuild the streaming bridge with the same
    /// post-processing settings the session started with.
    post_processor: Option<PostProcessor>,
    /// Collector task draining final pipeline events into the segment
    /// buffer. `stop` takes it out to await a full drain, so no segment is
    /// lost; `cancel` aborts it.
    collector: Option<tokio::task::JoinHandle<()>>,
    /// Frame pumps feeding the pipeline from the capture channels. They
    /// exit on their own when the engine closes the channels (pause/stop)
    /// and are re-created by `resume` (FR-3/task 2.3). `cancel` aborts them.
    pumps: Vec<tokio::task::JoinHandle<()>>,
    /// UIA speaker events collected live (Meeting mode only); resolved
    /// into attributions when the session persists (FR-4/FR-5).
    speaker_events: Arc<AsyncMutex<Vec<SpeakerEvent>>>,
    /// Mic gate of a mixed (mic + loopback) session: `Some` only there,
    /// because Meeting mode is where the meeting app's self-tile mute
    /// (and the overlay badge) can gate the mic track.
    mic_gate: Option<Arc<MicGate>>,
    /// Observer event collector + runner tasks (Meeting mode only);
    /// aborted by `stop`/`cancel` to end the UIA worker.
    observer_tasks: Vec<tokio::task::JoinHandle<()>>,
    /// VAD factory the pipeline started with, kept so each capture epoch's
    /// side-tap worker is built from the same detector source (D3).
    vad_factory: VadFactory,
    /// Latest epoch's per-side voice activity (task 2.4), shared between
    /// the capture-side mixer (writer, via the tap channel) and the
    /// attribution readers (live label, segment share queries).
    side_tap: Arc<Mutex<Option<SideTap>>>,
    /// The session's audio recorder, `None` when `save_recordings` is off or
    /// the file could not be created. One per session (not per epoch), so a
    /// recording spans a pause; `stop` finalizes it and `cancel` discards it.
    recorder: Option<Arc<AudioRecorder>>,
    /// Per-meeting background paragraph-correction queue; `None` when
    /// correction is off. The session's clone exists so `cancel` can revoke
    /// queued and in-flight turns; the collector holds its own clone and
    /// keeps enqueueing while it runs (design decision 4).
    correction_queue: Option<CorrectionQueue>,
    /// Signals the collector to seal the open paragraph at the pause/resume
    /// boundary: recording after a resume starts a fresh paragraph. Always
    /// created; a seal without correction enabled is a harmless no-op.
    correction_seal: watch::Sender<()>,
}

pub struct SessionManager {
    engine: Arc<dyn AudioCaptureEngine>,
    /// Meeting observer (UIA on Windows); `None` on other platforms or
    /// when speaker observation is unavailable.
    observer: Option<Arc<dyn MeetingObserver>>,
    storage: Arc<StorageManager>,
    active: Mutex<Option<ActiveSession>>,
}

/// Audio-side dependencies a session start needs, built from the app's
/// settings and the shared transcription manager. Shared by the live `start`
/// and the offline import so both wire the pipeline identically.
struct SessionDeps {
    vad_factory: VadFactory,
    transcriber: SegmentTranscriber,
    post_processor: Option<PostProcessor>,
    ensure_model: Option<ModelGate>,
    streaming: Option<Arc<TranscriptionManager>>,
}

/// Build the audio-side closures a session start needs. The rest of the
/// startup is app-independent and lives in `start_with`.
fn session_deps(app: &AppHandle) -> SessionDeps {
    let vad_factory: VadFactory = {
        let app = app.clone();
        Arc::new(move || {
            let backend = get_settings(&app).vad_backend;
            create_vad_detector(backend, &app)
        })
    };
    // The pipeline runs the transcriber on the blocking pool, so this closure
    // may call the engine synchronously (same mutex discipline as Handy's
    // dictation path).
    let tm = Arc::clone(app.state::<Arc<TranscriptionManager>>().inner());
    // Kick off the model load if it has not happened yet (the dictation flow
    // loads on first use; a Listen session may be the very first consumer).
    // `transcribe` blocks until an in-flight load finishes, so the first
    // segment just waits it out instead of failing with "Model is not loaded".
    tm.initiate_model_load(true);
    let transcriber: SegmentTranscriber = {
        let tm = Arc::clone(&tm);
        Arc::new(move |pcm: Vec<f32>| {
            // Self-healing beyond the startup gate: the model can still end
            // up unloaded mid-session (e.g. a manual unload racing the idle
            // watcher). Reload synchronously so the segment transcribes
            // instead of failing with "Model is not loaded".
            if let Err(e) = tm.ensure_model_loaded() {
                return Err(TranscribeError {
                    message: format!("{e:#}"),
                    retryable: true,
                });
            }
            tm.transcribe(pcm).map_err(|e| TranscribeError {
                message: format!("{e:#}"),
                retryable: true,
            })
        })
    };
    // Text post-processing (correction/polishing) reuses Handy's dictation
    // orchestration; a failed pass keeps the raw text inside
    // `process_transcription_output`.
    let post_processor: Option<PostProcessor> = if get_settings(app).post_process_enabled {
        let app = app.clone();
        Some(Arc::new(move |text: String| {
            let app = app.clone();
            Box::pin(async move {
                let processed = process_transcription_output(&app, &text, true).await;
                Ok(processed.final_text)
            })
        }))
    } else {
        None
    };
    let gate_tm = Arc::clone(&tm);
    let ensure_model: ModelGate = Arc::new(move || gate_tm.ensure_model_loaded());
    // Streaming models transcribe on Handy's live worker instead of the
    // VAD-segmented pipeline: the session then gets real-time captions and
    // persists exactly the committed lines, with no second pass over the same
    // audio. Non-streaming models keep the segmented batch path.
    //
    // The capability is deliberately NOT read here: `initiate_model_load`
    // above only kicks off a background load, so the selected model is still
    // unknown at this point and the probe would always report "no streaming",
    // silently pinning every session to the batch path. `start_with` re-checks
    // after its model gate has loaded the engine.
    let streaming = Some(Arc::clone(&tm));
    SessionDeps {
        vad_factory,
        transcriber,
        post_processor,
        ensure_model: Some(ensure_model),
        streaming,
    }
}

// The first callers of these entry points are the Tauri commands (task 4.x);
// until then the impl is intentionally unused from the binary's perspective.
#[allow(dead_code)]
impl SessionManager {
    pub fn new(
        engine: Arc<dyn AudioCaptureEngine>,
        observer: Option<Arc<dyn MeetingObserver>>,
        storage: Arc<StorageManager>,
    ) -> Self {
        Self {
            engine,
            observer,
            storage,
            active: Mutex::new(None),
        }
    }

    pub fn state(&self) -> SessionState {
        self.lock()
            .as_ref()
            .map_or(SessionState::Idle, |s| s.state)
    }

    /// Mode of the current (or last) session, if any.
    pub fn mode(&self) -> Option<SessionMode> {
        self.lock().as_ref().map(|s| s.mode)
    }

    /// Capture-source PID of the live session (the Meeting/Lecture loopback
    /// target), `None` when idle. The meeting monitor routes end hints by
    /// matching this against the process whose meeting just ended.
    pub fn process_id(&self) -> Option<u32> {
        self.lock().as_ref().and_then(|s| s.process_id)
    }

    pub fn overlay_details(&self) -> (bool, Option<super::processes::CaptureProcess>, bool) {
        self.lock().as_ref().map(|s| (s.overlay_visible, s.capture_source.clone(), s.mic_unavailable)).unwrap_or_default()
    }

    pub fn set_overlay_visible(&self, visible: bool) -> anyhow::Result<()> {
        let mut guard = self.lock();
        let active = guard.as_mut().filter(|s| !matches!(s.state, SessionState::Idle | SessionState::Done))
            .ok_or_else(|| anyhow::anyhow!("no active listen session"))?;
        active.overlay_visible = visible;
        Ok(())
    }

    /// Current mic gate of the live session as `(gated, auto_suspended)`;
    /// `None` when there is no session or no gateable mic track.
    pub fn mic_gate_state(&self) -> Option<(bool, bool)> {
        self.lock()
            .as_ref()
            .and_then(|s| s.mic_gate.as_ref().map(|g| (g.is_closed(), g.is_auto())))
    }

    /// Manual mic-gate toggle (the overlay badge click). Clears the auto
    /// flag: a manual decision always wins over meeting self-mute detection
    /// until the next self-tile mic transition.
    pub fn set_mic_gate(&self, app: &AppHandle, gated: bool) -> anyhow::Result<()> {
        let gate = {
            let guard = self.lock();
            let active = guard
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no listen session is running"))?;
            active
                .mic_gate
                .clone()
                .ok_or_else(|| anyhow::anyhow!("this session has no gateable microphone track"))?
        };
        gate.set(gated, false);
        let _ = ListenMicGateEvent {
            gated,
            auto_suspended: false,
        }
        .emit(app);
        Ok(())
    }

    /// Start a new session in `mode`. Track layout (FR-2/8/9): Meeting
    /// captures both tracks (`process_id` = the meeting app's PID),
    /// Lecture listens to the target process only, Dictation to the mic
    /// only — all sharing the same pipeline.
    pub async fn start(
        &self,
        app: &AppHandle,
        mode: SessionMode,
        process_id: Option<u32>,
        folder_id: Option<i64>,
    ) -> anyhow::Result<()> {
        let deps = session_deps(app);
        self.start_with(
            Some(app),
            mode,
            process_id,
            folder_id,
            deps.vad_factory,
            deps.transcriber,
            deps.post_processor,
            deps.ensure_model,
            deps.streaming,
        )
        .await?;

        // FR-6/P6: Handy's dictation shortcuts must not fight Listen for the
        // transcription engine while a session is recording.
        crate::shortcut::suspend_all_shortcuts(app);
        super::status_overlay::set_session_state(app, SessionState::Recording, Some(mode));
        Ok(())
    }

    /// Start an offline Import session from a local audio or video file and
    /// drive it to completion in the background. The file is decoded to 16 kHz
    /// mono before the session starts, so an unsupported or unreadable file is
    /// rejected here with the shared decoder message and leaves no meeting
    /// behind. On success the decoded samples stream into the pipeline as the
    /// lone far-side (loopback) track and, once the file is drained, the
    /// session is stopped so the meeting persists exactly like a finished live
    /// one. The existing session-state events carry progress (`Recording` ->
    /// `Finalizing` -> `Done`), so no separate import event surface is needed.
    pub async fn start_import(&self, app: &AppHandle, path: &Path) -> anyhow::Result<()> {
        let samples = super::import::decode_import(path)?;
        let deps = session_deps(app);
        let (sender, pacer) = self
            .start_import_with(
                Some(app),
                deps.vad_factory,
                deps.transcriber,
                deps.post_processor,
                deps.ensure_model,
                deps.streaming,
            )
            .await?;
        // FR-6/P6: hold Handy's dictation shortcuts while the import records,
        // exactly as a live session does; `stop` restores them.
        crate::shortcut::suspend_all_shortcuts(app);
        super::status_overlay::set_session_state(
            app,
            SessionState::Recording,
            Some(SessionMode::Import),
        );

        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            // Feed on the blocking pool. The bounded track channel applies
            // backpressure up to the pipeline's ASR rate, and `pacer` holds the
            // audio lag inside the side-tap ring's 90 s, so the collector still
            // finds every line's samples and speaker labels survive the
            // faster-than-realtime feed.
            let fed = tauri::async_runtime::spawn_blocking(move || {
                super::import::feed_import(samples, &sender, &pacer)
            })
            .await;
            match fed {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log::warn!("listen import feed ended early: {e:#}"),
                Err(e) => log::error!("listen import feed task panicked: {e}"),
            }
            // The file is drained (or the feed bailed): stop the session so it
            // finalizes and persists. A user stop/cancel may already have moved
            // the state on, so only stop a still-live session.
            let manager = app.state::<SessionManager>();
            if matches!(manager.state(), SessionState::Recording | SessionState::Paused) {
                if let Err(e) = manager.stop(&app).await {
                    log::error!("listen import stop failed: {e:#}");
                }
            }
        });
        Ok(())
    }

    /// App-independent startup used by `start` and the tests: start both
    /// capture tracks, build the pipeline, spawn the collector and frame
    /// pumps, then insert the session slot. `app` is `None` in tests, which
    /// disables the live-transcript broadcast (persistence is unaffected).
    async fn start_with(
        &self,
        app: Option<&AppHandle>,
        mode: SessionMode,
        process_id: Option<u32>,
        folder_id: Option<i64>,
        vad_factory: VadFactory,
        transcriber: SegmentTranscriber,
        post_processor: Option<PostProcessor>,
        ensure_model: Option<ModelGate>,
        streaming_candidate: Option<Arc<TranscriptionManager>>,
    ) -> anyhow::Result<()> {
        self.start_session_with(
            app,
            mode,
            process_id,
            folder_id,
            vad_factory,
            transcriber,
            post_processor,
            ensure_model,
            streaming_candidate,
            None,
            session_title_lookup,
        )
        .await
    }

    /// Start an offline Import session fed by an externally decoded file.
    /// Returns the sender the importer pushes decoded 16 kHz PCM chunks into
    /// and the pacing head the feed shares with the collector: they enter the
    /// pipeline as the lone far-side (loopback) track, so the meeting gets the
    /// same side tap, far-side `Speaker N` clusters and collector as a live
    /// Meeting, just with no live capture. The caller drops the sender and then
    /// `stop`s the session when the file is drained.
    async fn start_import_with(
        &self,
        app: Option<&AppHandle>,
        vad_factory: VadFactory,
        transcriber: SegmentTranscriber,
        post_processor: Option<PostProcessor>,
        ensure_model: Option<ModelGate>,
        streaming_candidate: Option<Arc<TranscriptionManager>>,
    ) -> anyhow::Result<(mpsc::Sender<AudioChunk>, Arc<super::import::ImportPacer>)> {
        let (loopback_tx, loopback_rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
        let pacer = Arc::new(super::import::ImportPacer::new());
        self.start_session_with(
            app,
            SessionMode::Import,
            None,
            None,
            vad_factory,
            transcriber,
            post_processor,
            ensure_model,
            streaming_candidate,
            Some((loopback_rx, Arc::clone(&pacer))),
            session_title_lookup,
        )
        .await?;
        Ok((loopback_tx, pacer))
    }

    /// Shared startup for every mode: live capture when `import_loopback` is
    /// `None`, or a file-fed Import when it carries the decoded far-side
    /// receiver and the pacing head the feed shares with the collector.
    #[allow(clippy::too_many_arguments)]
    async fn start_session_with(
        &self,
        app: Option<&AppHandle>,
        mode: SessionMode,
        process_id: Option<u32>,
        folder_id: Option<i64>,
        vad_factory: VadFactory,
        transcriber: SegmentTranscriber,
        post_processor: Option<PostProcessor>,
        ensure_model: Option<ModelGate>,
        streaming_candidate: Option<Arc<TranscriptionManager>>,
        import_loopback: Option<(mpsc::Receiver<AudioChunk>, Arc<super::import::ImportPacer>)>,
        lookup: impl FnOnce(u32) -> Option<String>,
    ) -> anyhow::Result<()> {
        // A finished session leaves only an empty husk in the slot (`stop`
        // drained the pipeline, collector, pumps and observers), so reclaim
        // it to honor the state table's `(Done, Start)` transition.
        //
        // `Finalizing` is also reclaimable: `stop_with` tears all runtime
        // resources down before persistence may bail out, leaving nothing
        // but the retry buffer and an in-progress DB row behind. Abandoning
        // the previous husk lets the user recover from a persist failure
        // (e.g. transient DB lock) by starting a fresh session instead of
        // being stuck in the Finalizing spinner forever.
        {
            let mut guard = self.lock();
            let reclaim = match guard.as_ref() {
                Some(s) => matches!(s.state, SessionState::Done | SessionState::Finalizing),
                None => false,
            };
            if reclaim {
                if let Some(abandoned) = guard.take() {
                    log::warn!(
                        "reclaiming listen session slot in state {:?}; meeting_id={} is left in-progress",
                        abandoned.state,
                        abandoned.meeting_id,
                    );
                }
            }
            if guard.is_some() {
                anyhow::bail!("a listen session is already running");
            }
        }
        // Model availability guarantee (design D3): block until a usable
        // model exists BEFORE any capture starts, so a missing model fails
        // the start cleanly with nothing to roll back and no orphan meeting
        // row. The gate runs on the blocking pool because it waits on a
        // condvar, which must not stall an async runtime worker.
        if let Some(ensure_model) = ensure_model {
            tokio::task::spawn_blocking(move || ensure_model())
                .await
                .expect("model gate task panicked")?;
        }
        // The loaded model is now known, so the streaming capability probe is
        // finally trustworthy: keep the live worker only for a model that
        // really streams and let everything else use the segmented pipeline.
        let streaming = streaming_candidate.filter(|tm| tm.model_supports_streaming());
        // No lock is held across the awaits below; the engine itself rejects
        // double-starts, and the slot is re-checked before insertion.
        //
        // Import is fed by the decoded file, not the capture engine, so its
        // loopback channel comes from the caller (`start_import_with`). Every
        // live mode creates its own loopback channel for the engine to fill.
        let import_feed = import_loopback.is_some();
        let (loopback_tx, loopback_rx, import_pacer) = match import_loopback {
            Some((rx, pacer)) => (None, rx, Some(pacer)),
            None => {
                let (tx, rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
                (Some(tx), rx, None)
            }
        };
        let (mic_tx, mic_rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
        let (pipeline_tx, pipeline_rx) =
            mpsc::channel::<PipelineEvent>(SEGMENT_CHANNEL_CAPACITY);

        let use_loopback = match mode {
            SessionMode::Meeting | SessionMode::Lecture => true,
            // Dictation joins the target app's loopback track only when the
            // user picked one; without a process it stays mic-only.
            SessionMode::Dictation => process_id.is_some(),
            // Import feeds the decoded file as its far-side (loopback) track;
            // that channel is supplied above, never a live capture.
            SessionMode::Import => import_feed,
        };
        let use_mic = matches!(mode, SessionMode::Meeting | SessionMode::Dictation);
        // One session-relative clock for every track of this session: each
        // capture epoch's first frame calibrates against it. Resume restarts
        // skip this call, so their timestamps continue across the pause gap.
        self.engine.begin_session();
        if import_feed {
            // File-fed Import: no live capture and no process id; the importer
            // owns the loopback sender. The mic side is closed below, so the
            // mixer treats it as ended and passes the far side through.
        } else if use_loopback {
            // Meeting branches on the picked process: a pid keeps the
            // process-tree path, no pid records the default render device's
            // mix instead. Lecture keeps the hard pid requirement. A
            // targeted activation failure degrades Meeting to the device
            // track rather than failing the start (design D3).
            let tx = loopback_tx.expect("live loopback keeps its sender");
            if let Some(pid) = process_id {
                // Clone keeps a sender alive for the device-track fallback:
                // the targeted attempt consumes its copy either way.
                if let Err(e) = self.engine.start_process_capture(pid, tx.clone()).await {
                    if !matches!(mode, SessionMode::Meeting) {
                        return Err(e.context("failed to start loopback capture track"));
                    }
                    log::warn!(
                        "process loopback unavailable for {mode:?}; degrading to the device mix: {e:#}"
                    );
                    self.engine
                        .start_device_capture(tx)
                        .await
                        .map_err(|e| e.context("failed to start device loopback capture track"))?;
                }
            } else if matches!(mode, SessionMode::Meeting) {
                self.engine
                    .start_device_capture(tx)
                    .await
                    .map_err(|e| e.context("failed to start device loopback capture track"))?;
            } else {
                anyhow::bail!("{mode:?} mode requires the target app's process id");
            }
        } else {
            // No loopback track: closing the channel ends that pump cleanly.
            drop(loopback_tx);
        }
        let mut mic_unavailable = false;
        if use_mic {
            // Best-effort mic capture. A session without a loopback track
            // (pid-less dictation) is mic-only, so a missing default input
            // device is a hard failure there. Dual-track sessions (Meeting,
            // dictation with a picked app) degrade to loopback-only and log
            // the degradation so the UI can surface a warning later. This
            // lets users start on desktops without a microphone or when the
            // mic privacy toggle is flipped off.
            //
            // NOTE: `start_mic_capture` takes `tx` by value; inside the Err
            // arm `mic_tx` is already moved regardless of success, so the
            // sender ends up dropped on both paths and the mic pump exits
            // cleanly whether or not capture was started.
            if let Err(e) = self.engine.start_mic_capture(mic_tx).await {
                if !use_loopback {
                    return Err(e.context("failed to start microphone capture track"));
                }
                mic_unavailable = true;
                log::warn!(
                    "microphone capture unavailable for {mode:?}; degrading to loopback-only: {e:#}"
                );
                // No explicit drop(mic_tx) here — the sender was moved into
                // `start_mic_capture` and already dropped inside the call.
            }
        } else {
            drop(mic_tx);
        }

        // Audio-side configuration (design §5.1): lecture chapters break on
        // >= 2 s of silence; the other modes have no chapter concept.
        let options = SessionOptions {
            endpoint_silence_ms: ENDPOINT_SILENCE_MS,
            chapter_silence_ms: matches!(mode, SessionMode::Lecture)
                .then_some(LECTURE_CHAPTER_SILENCE_MS),
            max_segment_ms: Some(MAX_SEGMENT_MS),
        };
        // Dual-track sessions (Meeting, dictation with a picked app) mix the
        // mic and loopback tracks into ONE stream before the pipeline (FR1);
        // the pipeline then owns a single segmenter. Sessions with one active
        // track keep their single track unchanged (FR4).
        //
        // Import always runs the mix path with only the far side live, so it
        // gets the same side tap, far-side clusters and collector as a Meeting
        // (the near/mic side is closed, so the mixer passes far through).
        let mix = import_feed || (use_loopback && use_mic);
        // Mic gate exists only for mixed sessions (Meeting): that is where
        // a meeting app's in-app mute can auto-suspend the mic track.
        let mic_gate = mix.then(|| Arc::new(MicGate::default()));
        let tracks: &[TrackId] = if mix {
            &[TrackId::Mixed]
        } else if use_loopback {
            &[TrackId::Loopback]
        } else {
            &[TrackId::Mic]
        };

        // Keep one sender for the session's whole life: the collector must not
        // exit early when a streaming bridge is torn down and rebuilt across a
        // pause, and `stop` closes it explicitly after the source is drained.
        let keep_tx = pipeline_tx.clone();
        // Retained so a streaming `resume` can rebuild the bridge with the same
        // post-processing policy (the segmented pipeline owns its own copy).
        let post_processor_keep = post_processor.clone();
        // Retained so `resume` can spawn each new capture epoch's side-tap
        // worker from the same detector source the pipeline started with.
        let vad_factory_keep = Arc::clone(&vad_factory);
        // Two transcription sources share one persistence path. The segmented
        // source owns a per-session pipeline; the streaming source feeds the
        // shared live worker and bridges its committed lines into the same
        // pipeline event channel (`pipeline_tx`), so the collector, merging,
        // speaker attribution, chapters and storage stay identical.
        // Wall-clock session start: the base that rebases capture-relative
        // timestamps both when persisting and when emitting the live events
        // (so UIs show real time). Captured before the pipeline starts so the
        // streaming worker emits caption timestamps on the same base.
        let started_at = Utc::now().timestamp_millis();
        let mut bridge: Option<tokio::task::JoinHandle<()>> = None;
        let pipeline = match streaming.as_ref() {
            Some(tm) => {
                let Some(lines_rx) = tm.start_stream_with_lines(started_at) else {
                    let _ = self.engine.stop().await;
                    anyhow::bail!("a live streaming transcription is already running");
                };
                bridge = Some(spawn_stream_bridge(lines_rx, pipeline_tx, post_processor));
                SessionPipeline::Streaming(Arc::clone(tm))
            }
            None => match ExternalAudioSession::start(
                options,
                tracks,
                vad_factory,
                transcriber,
                post_processor,
                pipeline_tx,
            ) {
                Ok(session) => SessionPipeline::Segmented(session),
                // Roll the capture back so a failed start leaves no stray
                // loopback/mic stream behind.
                Err(e) => {
                    let _ = self.engine.stop().await;
                    return Err(e);
                }
            },
        };

        // The active meeting row (FR-1) is created only after capture and
        // pipeline startup have both succeeded and before `Recording` is
        // emitted; a failure here rolls capture back instead of recording
        // without a queryable active meeting.
        //
        // The title is resolved once, here: a Meeting takes the subject its
        // target app is showing when the monitor (or the one-shot fallback)
        // captured one, every other mode falls back to the timestamp. Later
        // detections never rewrite it, and pause/resume reuses this row.
        let title = resolve_session_title(mode, process_id, started_at, lookup);
        let meeting_id = match self
            .storage
            .create_active_meeting(mode.as_str(), &title, started_at)
        {
            Ok(id) => id,
            Err(e) => {
                let _ = self.engine.stop().await;
                return Err(e.context("create active meeting row"));
            }
        };
        // File the meeting into the Space the session was started from. "My
        // Notes" is `None`, so nothing is written for the unfiled default.
        if let Some(folder_id) = folder_id {
            if let Err(e) = self.storage.set_meeting_folder(meeting_id, Some(folder_id)) {
                let _ = self.engine.stop().await;
                return Err(e.context("file the meeting into its Space"));
            }
        }

        // Record the session's own mixed stream to disk (design decisions 1/2):
        // one file per meeting, next to `listen.db`, kept alive across a pause
        // by storing the handle on the session rather than on an epoch. A
        // recording is optional — a failed file creation or the master switch
        // off just means this meeting has no audio.
        let recorder = match app.map(|app| get_settings(app).save_recordings).unwrap_or(true) {
            true => {
                // File names carry the meeting's stable uuid (spec:
                // meeting-{uuid}.flac) so identities survive sync; fall back
                // to the row id if the lookup fails so recording keeps working.
                let file_name = match self.storage.meeting_uuid(meeting_id) {
                    Ok(Some(uuid)) => format!("meeting-{uuid}.flac"),
                    _ => format!("meeting-{meeting_id}.flac"),
                };
                let path = self.storage.audio_dir().join(file_name);
                match AudioRecorder::spawn(&path) {
                    Ok(recorder) => Some(Arc::new(recorder)),
                    Err(e) => {
                        log::warn!("listen recording unavailable for meeting {meeting_id}: {e:#}");
                        None
                    }
                }
            }
            false => None,
        };

        let segments = Arc::new(AsyncMutex::new(CollectorRetry::default()));
        let speaker_events = Arc::new(AsyncMutex::new(Vec::new()));
        let far_end = self.engine.far_end_activity();
        // Per-side voice activity for attribution (task 2.4): the epoch's
        // mixer mirrors every mixed span into the side-tap worker; the
        // shared slot lets the live label and the stop-time attribution
        // query spans after the mixer task is gone.
        let side_tap = Arc::new(Mutex::new(None));
        let tap_tx = spawn_side_tap(&side_tap, &vad_factory_keep, mix);
        let attribution_mode = app
            .map(|app| get_settings(app).speaker_attribution_mode)
            .unwrap_or_default();
        let identity = build_identity(app, mode, attribution_mode).map(Arc::new);
        let live_identity = identity.as_ref()
            .filter(|_| attribution_mode == SpeakerAttributionMode::On).cloned();
        let observer_tasks = spawn_observer_tasks(
            self.observer.as_ref(),
            mode,
            process_id,
            Arc::clone(&speaker_events),
            mic_gate.clone(),
            far_end.clone(),
            Arc::clone(&side_tap),
            app.cloned(),
            live_identity, Arc::clone(&self.storage), meeting_id,
        );
        // Paragraph mode is decided once at session start (design decision 5).
        // The queue handle is cloned into the session slot so `cancel` can
        // revoke queued and in-flight turns; the collector's copy keeps
        // enqueueing while it runs, and the workers drain the backlog after
        // every handle is gone — nobody waits on a model (design decision 4).
        let (breaker, correction_queue) = app
            .filter(|app| get_settings(app).listen_correction_enabled)
            .map(|app| {
                let settings = get_settings(app);
                (
                    Some(ParagraphBreaker::new(
                        settings.listen_correction_batch_lines_clamped() as usize,
                    )),
                    Some(CorrectionQueue::spawn(
                        Some(app.clone()),
                        Arc::clone(&self.storage),
                        meeting_id,
                        settings.listen_correction_backend,
                    )),
                )
            })
            .unwrap_or((None, None));
        let (correction_seal, seal_rx) = watch::channel(());
        let collector = spawn_collector(
            app.cloned(),
            mode,
            Arc::clone(&self.storage),
            meeting_id,
            started_at,
            Arc::clone(&segments),
            Arc::clone(&speaker_events),
            far_end,
            Arc::clone(&side_tap),
            identity,
            attribution_mode,
            line_wait_for(import_feed),
            import_pacer,
            pipeline_rx,
            breaker,
            correction_queue.clone(),
            seal_rx,
        );
        let pumps = match &pipeline {
            SessionPipeline::Segmented(session) => spawn_frame_pumps(
                session.session_id(),
                session.input_sender(),
                mix,
                mic_gate.clone(),
                tap_tx.clone(),
                loopback_rx,
                mic_rx,
                recorder.clone(),
            ),
            // The streaming source takes the same mixed 16 kHz mono stream the
            // segmented mixed path produces, so one pump layout serves both.
            SessionPipeline::Streaming(tm) => spawn_stream_pumps(
                tm.stream_router(),
                mic_gate.clone(),
                tap_tx,
                loopback_rx,
                mic_rx,
                recorder.clone(),
            ),
        };

        // Insert the session slot, or roll our capture back when a
        // concurrent start won the race. The lock must be released before
        // the async `stop` so the future stays `Send` for the command.
        // The source and bridge travel in `Option`s so the losing branch can
        // still tear them down after the winning branch moved them in.
        let mut pending_pipeline = Some(pipeline);
        let mut pending_bridge = bridge;
        let mut pending_recorder = recorder;
        let capture_source = process_id.and_then(|pid| {
            let mut source = super::processes::list_capture_processes()
                .ok()?.into_iter().find(|p| p.process_id == pid)?;
            #[cfg(windows)]
            { source.icon_url = super::processes::process_icon(pid); }
            Some(source)
        });
        let race_lost = {
            let mut guard = self.lock();
            if guard.is_some() {
                true
            } else {
                *guard = Some(ActiveSession {
                    meeting_id,
                    mode,
                    state: SessionState::Recording,
                    started_at,
                    process_id,
                    capture_source,
                    overlay_visible: true,
                    mic_unavailable,
                    segments,
                    pipeline: pending_pipeline.take(),
                    pipeline_tx: Some(keep_tx),
                    bridge: pending_bridge.take(),
                    post_processor: post_processor_keep,
                    collector: Some(collector),
                    pumps,
                    speaker_events,
                    mic_gate,
                    observer_tasks,
                    vad_factory: vad_factory_keep,
                    side_tap,
                    recorder: pending_recorder.take(),
                    correction_queue: correction_queue.clone(),
                    correction_seal,
                });
                false
            }
        };
        if race_lost {
            // The collector was already spawned but the session never took
            // ownership: revoke its correction work (the meeting row below
            // is deleted, so no queued turn could commit anyway) and let
            // the dropping handles end the queue workers.
            if let Some(queue) = &correction_queue {
                queue.cancel();
            }
            // Remove the active row so no orphaned in-progress meeting
            // stays visible to the MCP server, then roll capture back. A
            // streaming source must be cancelled explicitly, otherwise its
            // worker would keep the single ASR engine leased.
            if let Some(bridge) = pending_bridge {
                bridge.abort();
            }
            if let Some(pipeline) = pending_pipeline {
                pipeline.cancel().await;
            }
            if let Err(e) = self.storage.delete_meeting(meeting_id) {
                log::warn!("failed to remove raced-out active meeting: {e:#}");
            }
            // No session owns this recording: discard the partial file.
            if let Some(recorder) = pending_recorder {
                recorder.discard();
            }
            let _ = self.engine.stop().await;
            anyhow::bail!("a listen session is already running");
        }
        Ok(())
    }

    /// Real pause (FR-3): stop both capture tracks and let the frame pumps
    /// wind down (the engine closing the channels ends them), then
    /// transition to `Paused`.
    pub async fn pause(&self, app: &AppHandle) -> anyhow::Result<()> {
        self.pause_with().await?;
        self.emit_current_state(app);
        Ok(())
    }

    /// Real resume (FR-3): restart both capture tracks from the saved
    /// source and reattach fresh frame pumps to the still-running pipeline.
    pub async fn resume(&self, app: &AppHandle) -> anyhow::Result<()> {
        self.resume_with().await?;
        self.emit_current_state(app);
        Ok(())
    }

    /// App-independent pause used by `pause` and the tests. The transition
    /// only happens after the capture is actually stopped: the pipeline and
    /// collector stay alive so already-accepted audio finishes processing,
    /// and `resume_with` reattaches new pumps via `input_sender()`.
    async fn pause_with(&self) -> anyhow::Result<()> {
        let (pumps, streaming) = {
            let mut guard = self.lock();
            let active = guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("no listen session is running"))?;
            if active.state != SessionState::Recording {
                anyhow::bail!("cannot pause a session in state {:?}", active.state);
            }
            let streaming = match active.pipeline.as_ref() {
                Some(SessionPipeline::Streaming(tm)) => Some(Arc::clone(tm)),
                _ => None,
            };
            (std::mem::take(&mut active.pumps), streaming)
        };
        self.engine.stop().await?;
        for pump in pumps {
            let _ = pump.await;
        }
        // A streaming session finalizes (not cancels) on pause so a line the
        // model already committed is persisted rather than dropped; `resume`
        // starts a fresh stream on the same engine.
        if let Some(tm) = streaming {
            if let Err(e) = tm.finalize_stream() {
                log::warn!("listen stream pause-finalize failed: {e:#}");
            }
        }
        self.apply_event(SessionEvent::Pause)?;
        Ok(())
    }

    /// App-independent resume used by `resume` and the tests: same track
    /// layout as `start_with`, restarting from the saved `process_id`.
    /// `Recording` is only claimed once both tracks are live; a failed
    /// resume keeps the session `Paused` and reports the error.
    async fn resume_with(&self) -> anyhow::Result<()> {
        let (
            mode,
            process_id,
            started_at,
            segment_frames,
            streaming,
            pipeline_tx,
            post_processor,
            mic_gate,
            vad_factory,
            side_tap,
            recorder,
        ) = {
            let guard = self.lock();
            let active = guard
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("no listen session is running"))?;
            if active.state != SessionState::Paused {
                anyhow::bail!("cannot resume a session in state {:?}", active.state);
            }
            let pipeline = active
                .pipeline
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("paused session lost its audio source"))?;
            // The segmented path reattaches pumps to the still-running
            // pipeline; the streaming path has no per-session pipeline and
            // restarts the live worker instead.
            let segment_frames = match pipeline {
                SessionPipeline::Segmented(session) => {
                    Some((session.session_id(), session.input_sender()))
                }
                SessionPipeline::Streaming(_) => None,
            };
            let streaming = match pipeline {
                SessionPipeline::Streaming(tm) => Some(Arc::clone(tm)),
                SessionPipeline::Segmented(_) => None,
            };
            (
                active.mode,
                active.process_id,
                active.started_at,
                segment_frames,
                streaming,
                active.pipeline_tx.clone(),
                active.post_processor.clone(),
                active.mic_gate.clone(),
                active.vad_factory.clone(),
                Arc::clone(&active.side_tap),
                active.recorder.clone(),
            )
        };

        let (loopback_tx, loopback_rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
        let (mic_tx, mic_rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
        let use_loopback = match mode {
            SessionMode::Meeting | SessionMode::Lecture => true,
            // Mirror `start_with`: dictation only rejoins the loopback
            // track when the session was started with a picked process.
            SessionMode::Dictation => process_id.is_some(),
            // Import is never resumed through this path (no capture tracks).
            SessionMode::Import => false,
        };
        let use_mic = matches!(mode, SessionMode::Meeting | SessionMode::Dictation);
        if use_loopback {
            // Mirror `start_with`: Meeting branches on the saved pid (a
            // pid-less Meeting resumes on the device mix, a targeted
            // activation failure degrades to it), while Lecture keeps the
            // hard pid requirement.
            if let Some(pid) = process_id {
                if let Err(e) = self.engine.start_process_capture(pid, loopback_tx.clone()).await {
                    if !matches!(mode, SessionMode::Meeting) {
                        return Err(e.context("failed to resume loopback capture track"));
                    }
                    log::warn!(
                        "process loopback unavailable on resume for {mode:?}; degrading to the device mix: {e:#}"
                    );
                    self.engine
                        .start_device_capture(loopback_tx)
                        .await
                        .map_err(|e| e.context("failed to resume device loopback capture track"))?;
                }
            } else if matches!(mode, SessionMode::Meeting) {
                self.engine
                    .start_device_capture(loopback_tx)
                    .await
                    .map_err(|e| e.context("failed to resume device loopback capture track"))?;
            } else {
                anyhow::bail!("{mode:?} mode requires the target app's process id");
            }
        } else {
            drop(loopback_tx);
        }
        let mut mic_unavailable = false;
        if use_mic {
            // Mirror `start_with`'s best-effort mic policy: a session
            // without a loopback track (pid-less dictation) hard-fails on a
            // missing mic; dual-track sessions degrade gracefully to
            // loopback-only so a resumed session is never stuck just because
            // the mic privacy toggle flipped between pause and resume. The
            // loopback track (already live above) is NOT rolled back on mic
            // failure for dual-track sessions.
            //
            // Same ownership note as `start_with`: `start_mic_capture`
            // takes `mic_tx` by value, so inside the Err arm below the
            // sender is already gone (dropped by the failed call).
            if let Err(e) = self.engine.start_mic_capture(mic_tx).await {
                if !use_loopback {
                    let _ = self.engine.stop().await;
                    return Err(e.context("failed to resume microphone capture track"));
                }
                mic_unavailable = true;
                log::warn!(
                    "microphone capture unavailable on resume for {mode:?}; degrading to loopback-only: {e:#}"
                );
            }
        } else {
            drop(mic_tx);
        }

        // Mirror `start_with`: dual-track sessions resume with the mixer, so
        // the pipeline's `Mixed` track layout stays consistent across the
        // pause (FR8). The pause dropped the epoch's mixer, which closed the
        // old tap channel and ended its worker: spawn a fresh side-tap epoch.
        let mix = use_loopback && use_mic;
        let tap_tx = spawn_side_tap(&side_tap, &vad_factory, mix);
        let (pumps, bridge) = match &streaming {
            None => {
                let (session_id, input) = segment_frames
                    .expect("a segmented session keeps its pipeline sender");
                (
                    spawn_frame_pumps(
                        session_id,
                        input,
                        mix,
                        mic_gate,
                        tap_tx,
                        loopback_rx,
                        mic_rx,
                        recorder,
                    ),
                    None,
                )
            }
            Some(tm) => {
                let Some(lines_rx) = tm.start_stream_with_lines(started_at) else {
                    let _ = self.engine.stop().await;
                    anyhow::bail!("a live streaming transcription is already running");
                };
                let Some(pipeline_tx) = pipeline_tx else {
                    let _ = self.engine.stop().await;
                    tm.cancel_stream();
                    anyhow::bail!("paused session lost its pipeline channel");
                };
                (
                    spawn_stream_pumps(
                        tm.stream_router(),
                        mic_gate,
                        tap_tx,
                        loopback_rx,
                        mic_rx,
                        recorder,
                    ),
                    Some(spawn_stream_bridge(lines_rx, pipeline_tx, post_processor)),
                )
            }
        };

        // Both tracks are live: flip to Recording and store the pumps in
        // one step. A concurrent command may have stopped the session
        // meanwhile — tear the fresh captures down instead of resurrecting.
        // The lock is released before the async rollback so the future
        // stays `Send` for the command.
        let mut pending_bridge = bridge;
        let conflict = {
            let mut guard = self.lock();
            match guard.as_mut() {
                None => Some("no listen session is running".to_string()),
                Some(active) if active.state != SessionState::Paused => Some(format!(
                    "cannot resume a session in state {:?}",
                    active.state
                )),
                Some(active) => {
                    active.mic_unavailable = mic_unavailable;
                    active.state = next_state(active.state, SessionEvent::Resume)
                        .expect("Paused -> Recording is a legal transition");
                    active.pumps = pumps;
                    active.bridge = pending_bridge.take();
                    // New paragraph after a resume (design decision 4): the
                    // collector seals once the lines produced before the
                    // pause have been absorbed (checked after each event).
                    let _ = active.correction_seal.send(());
                    None
                }
            }
        };
        if let Some(message) = conflict {
            if let Some(bridge) = pending_bridge {
                bridge.abort();
            }
            if let Some(tm) = &streaming {
                tm.cancel_stream();
            }
            let _ = self.engine.stop().await;
            anyhow::bail!("{message}");
        }
        Ok(())
    }

    /// Normal teardown: stop capture, drain the pipeline (flush the open
    /// segment and the FIFO queue), then mark `Done` and restore the
    /// shortcuts.
    pub async fn stop(&self, app: &AppHandle) -> anyhow::Result<()> {
        // Show the working state while the (potentially slow) drain runs;
        // `stop_with` validates the session and flips the slot first.
        if let Some(mode) = self.mode() {
            super::status_overlay::set_session_state(app, SessionState::Finalizing, Some(mode));
        }
        if let Err(e) = self.stop_with().await {
            // The pipeline, pumps and collector are already torn down when
            // this fails, so nothing records anymore: broadcast Done so the
            // status overlay hides instead of spinning "Finalizing..."
            // forever. The slot keeps its Finalizing husk, so a retried
            // stop can still persist the buffered segments.
            log::error!("listen session stop failed: {e:#}");
            super::status_overlay::set_session_state(app, SessionState::Done, self.mode());
            return Err(e);
        }
        super::status_overlay::set_session_state(app, SessionState::Done, self.mode());
        crate::shortcut::resume_all_shortcuts(app);
        Ok(())
    }

    /// App-independent stop used by `stop` and the tests: stop capture,
    /// await the frame pumps (they flush buffered frames into the pipeline
    /// before exiting), drain the pipeline, await the collector and persist
    /// the finished session.
    async fn stop_with(&self) -> anyhow::Result<()> {
        let (
            meeting_id,
            started_at,
            segments,
            collector,
            pipeline,
            pumps,
            observer_tasks,
            speaker_events,
            bridge,
            pipeline_tx,
            side_tap,
            recorder,
            correction_queue,
        ) = {
            let mut guard = self.lock();
            let active = guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("no listen session is running"))?;
            // `Finalizing` re-entry is the retry of a failed finalization:
            // capture and pipeline are already torn down, only persistence
            // remains.
            if active.state != SessionState::Finalizing {
                active.state =
                    next_state(active.state, SessionEvent::Stop).ok_or_else(|| {
                        anyhow::anyhow!("cannot stop a session in state {:?}", active.state)
                    })?;
            }
            (
                active.meeting_id,
                active.started_at,
                Arc::clone(&active.segments),
                active.collector.take(),
                active.pipeline.take(),
                std::mem::take(&mut active.pumps),
                active.observer_tasks.drain(..).collect::<Vec<_>>(),
                Arc::clone(&active.speaker_events),
                active.bridge.take(),
                active.pipeline_tx.take(),
                Arc::clone(&active.side_tap),
                active.recorder.clone(),
                active.correction_queue.take(),
            )
        };

        // End the UIA event flow before persisting: aborting the collector
        // drops the event receiver, which makes the observer worker exit on
        // its own, so no events arrive while attribution runs below.
        for task in observer_tasks {
            task.abort();
        }

        // The engine stop closes the capture channels: both frame pumps
        // flush their remaining frames into the pipeline input and exit;
        // only then is the pipeline drained, which flushes the open segment
        // and waits until every queued segment finished ASR and was
        // delivered to the collector.
        self.engine.stop().await?;
        for pump in pumps {
            let _ = pump.await;
        }
        if let Some(pipeline) = pipeline {
            pipeline.stop().await;
        }
        // The streaming bridge flushes its last held line once the worker's
        // line channel closes (the finalize above ends it), so await it before
        // ending the collector.
        if let Some(bridge) = bridge {
            if let Err(e) = bridge.await {
                log::warn!("listen stream bridge task ended abnormally: {e}");
            }
        }
        // Last sender: closing the pipeline channel is what lets the collector
        // drain every queued event and exit.
        drop(pipeline_tx);
        if let Some(collector) = collector {
            if let Err(e) = collector.await {
                log::warn!("listen collector task ended abnormally: {e}");
            }
        }
        // The collector sealed and enqueued the tail before exiting, so the
        // session's queue clone is no longer needed (design decision 4):
        // dropping it — without cancel — lets the workers drain everything
        // already queued and exit, while stop itself never waits on a model.
        drop(correction_queue);

        // Persist everything the live collector failed to append (design
        // §Failure Policy): the pipeline is fully drained, so no new final
        // segment can arrive. Retries run through the same shared mapping
        // as the incremental path, now with the complete UIA timeline.
        // Capture timestamps are relative to the session start (P1) and are
        // rebased onto the wall clock by the shared helper.
        let ended_at = Utc::now().timestamp_millis();
        let events = speaker_events.lock().await.clone();
        let far_end = self.engine.far_end_activity();
        let mut buffer = segments.lock().await;
        if let Some(voice) = &mut buffer.voice {
            voice.retry()?;
            buffer.voice = None;
        }
        let side_tap = side_tap.lock().expect("side tap slot poisoned");
        let timeline_end_ms = buffer.legacy.iter().map(|s| s.end_ms).max().unwrap_or(0);
        let timeline = SpeakerTimeline::from_events(&events, timeline_end_ms);
        let pending = std::mem::take(&mut buffer.legacy);
        let mut still_failed = Vec::new();
        for segment in &pending {
            let (mut input, name) = build_segment_input(
                segment,
                &timeline,
                far_end.as_deref(),
                side_tap.as_ref(),
                started_at,
            );
            input.speaker_id = Some(uia_speaker_id(&self.storage, name.as_deref()));
            if let Err(e) = self.storage.append_meeting_segment(meeting_id, &input) {
                log::error!("listen segment retry failed; meeting stays in progress: {e:#}");
                still_failed.push(segment.clone());
            }
        }
        let failures = still_failed.len();
        buffer.legacy = still_failed;
        drop(side_tap);
        drop(buffer);

        // The row must not be marked complete while accepted segments
        // remain unpersisted: report a retryable finalization error and
        // leave the active row queryable (never claim saved content that
        // is not on disk).
        if failures > 0 {
            anyhow::bail!(
                "{failures} accepted segment(s) could not be saved; the meeting \
                 stays in progress and stop can be retried"
            );
        }
        // Last look at the UIA mic state: a cluster that crossed the naming thresholds in the
        // final seconds still gets its name before the meeting closes.
        auto_names::run(&self.storage, None, meeting_id, &events, (ended_at - started_at).max(0) as u64);
        self.storage.complete_meeting(meeting_id, ended_at)?;

        // Finalize the session's recording last: the engine stop above closed
        // the capture channels, so no more chunks can be pushed and the
        // encoder can be drained safely. A meeting that captured no audio
        // (muted mic, master switch off, capture failure) simply has no
        // recording row; the file is part of this meeting and is removed with
        // it. A finalize failure never fails the stop — the transcript is
        // already saved and the recording is best-effort.
        if let Some(recorder) = recorder {
            match recorder.finish() {
                Ok(Some(summary)) => {
                    let (sample_rate, channels) = audio_recorder::codec_params();
                    let audio = AudioRecording {
                        meeting_id,
                        path: recorder.path().to_string_lossy().into_owned(),
                        codec: "flac".to_string(),
                        sample_rate,
                        channels,
                        duration_ms: summary.duration_ms() as i64,
                        bytes: summary.bytes as i64,
                        created_at: ended_at,
                    };
                    if let Err(e) = self.storage.save_audio(&audio) {
                        log::warn!(
                            "failed to save recording metadata for meeting {meeting_id}: {e:#}"
                        );
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    log::warn!("failed to finalize recording for meeting {meeting_id}: {e:#}")
                }
            }
        }

        // Mark the slot Done; the `stop` shell broadcasts the state and
        // restores the shortcuts.
        let mut guard = self.lock();
        if let Some(active) = guard.as_mut() {
            if let Some(done) = next_state(active.state, SessionEvent::Finish) {
                active.state = done;
            }
        }
        Ok(())
    }

    /// Abandon the session: tear everything down, discard buffered segments
    /// and always restore the shortcuts (P6: safe on every exit path).
    pub async fn cancel(&self, app: &AppHandle) {
        self.cancel_with().await;
        crate::shortcut::resume_all_shortcuts(app);
        super::status_overlay::set_session_state(app, SessionState::Idle, None);
    }

    /// App-independent cancel used by `cancel` and the tests: take the slot
    /// (discarding all buffered segments), then abort every worker.
    async fn cancel_with(&self) {
        let active = { self.lock().take() };
        let _ = self.engine.stop().await;
        if let Some(active) = active {
            // Revoke queued and in-flight correction turns first (design
            // decision 4): the meeting row and its segments are deleted
            // below, so a surviving result could never commit and would
            // only waste a model call. The cancel flag also makes enqueue
            // refuse if the collector races ahead before its abort lands.
            if let Some(queue) = active.correction_queue.as_ref() {
                queue.cancel();
            }
            for task in active.observer_tasks {
                task.abort();
            }
            // Frame pumps die with the closed capture channels (engine
            // stop) or are aborted below if they are stuck on a saturated
            // pipeline input; aborting the collector drops the event
            // receiver. Draining the pipeline lets its blocking workers
            // wind down cleanly.
            for pump in active.pumps {
                pump.abort();
            }
            if let Some(collector) = active.collector {
                collector.abort();
            }
            if let Some(bridge) = active.bridge {
                bridge.abort();
            }
            if let Some(pipeline) = active.pipeline {
                // Cancel, not finalize: the session is being discarded, and a
                // streaming worker must release the ASR engine promptly.
                pipeline.cancel().await;
            }
            // Cancel is the explicit discard: remove the active row and all
            // of its persisted segments (task 1.4). Best effort — the session
            // is going away either way, and the collector is already stopped
            // so no new segments can appear after the delete.
            if let Err(e) = self.storage.delete_meeting(active.meeting_id) {
                log::warn!("failed to delete cancelled meeting row: {e:#}");
            }
            // Cancel is an explicit discard: drop the recording's partial file
            // too, since the meeting row it belongs to is gone.
            if let Some(recorder) = active.recorder {
                recorder.discard();
            }
        }
    }

    /// App exit with a session still live (tray Quit mid-recording): finish
    /// it like a user stop — streaming finalize, persist the remaining
    /// segments, write `ended_at` — instead of letting the process drop the
    /// uncommitted transcript. The overlay shows the drain; shortcuts are not
    /// restored since the process ends right after.
    async fn finalize_for_exit(&self, app: &AppHandle) {
        if matches!(self.state(), SessionState::Recording | SessionState::Paused) {
            super::status_overlay::set_session_state(app, SessionState::Finalizing, self.mode());
        }
        if let Err(e) = self.finalize_for_exit_with().await {
            log::warn!(
                "listen session finalize on exit failed; the meeting stays in progress: {e:#}"
            );
        }
    }

    /// App-independent exit finalize used by `finalize_for_exit` and the
    /// tests. A stop that is already draining (Stop, then Quit) is awaited
    /// rather than raced: a second `stop_with` would take the retry path and
    /// complete the row before the drain delivered its last segments. A stop
    /// that failed earlier stays `Finalizing`, so exit gives up at the limit.
    async fn finalize_for_exit_with(&self) -> anyhow::Result<()> {
        match self.state() {
            SessionState::Recording | SessionState::Paused => self.stop_with().await,
            SessionState::Finalizing => {
                while self.state() == SessionState::Finalizing {
                    tokio::time::sleep(EXIT_STOP_POLL_INTERVAL).await;
                }
                Ok(())
            }
            SessionState::Idle | SessionState::Done => Ok(()),
        }
    }

    fn apply_event(&self, event: SessionEvent) -> anyhow::Result<()> {
        let mut guard = self.lock();
        let active = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no listen session is running"))?;
        active.state = next_state(active.state, event).ok_or_else(|| {
            anyhow::anyhow!("cannot apply {event:?} in state {:?}", active.state)
        })?;
        Ok(())
    }

    /// Broadcast the live session's current state to the overlays.
    fn emit_current_state(&self, app: &AppHandle) {
        let current = self.lock().as_ref().map(|s| (s.state, s.mode));
        if let Some((state, mode)) = current {
            super::status_overlay::set_session_state(app, state, Some(mode));
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<ActiveSession>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Set once app exit started finalizing the live session; further exit
/// requests (a second Quit) are held until that finalize ends.
static EXIT_FINALIZE_STARTED: AtomicBool = AtomicBool::new(false);
/// Set once that finalize ended (saved, failed or timed out): the exit it
/// re-requests must pass through.
static EXIT_FINALIZE_DONE: AtomicBool = AtomicBool::new(false);

/// `RunEvent::ExitRequested` hook; true means the caller must prevent this
/// exit. Quitting mid-recording used to run only the exit teardown, so the
/// stream's uncommitted lines were lost and the meeting kept `ended_at`
/// NULL. A live session is now finalized first (bounded by
/// `EXIT_FINALIZE_TIMEOUT`), then the exit is re-requested with `code`, so
/// the regular teardown (model unload) runs after the transcript is saved.
pub fn hold_exit_for_finalize(app: &AppHandle, code: Option<i32>) -> bool {
    if EXIT_FINALIZE_DONE.load(Ordering::SeqCst) {
        return false;
    }
    if EXIT_FINALIZE_STARTED.load(Ordering::SeqCst) {
        return true;
    }
    let live = app.try_state::<SessionManager>().is_some_and(|manager| {
        matches!(
            manager.state(),
            SessionState::Recording | SessionState::Paused | SessionState::Finalizing
        )
    });
    if !live {
        return false;
    }
    EXIT_FINALIZE_STARTED.store(true, Ordering::SeqCst);
    log::info!("app exit held until the live listen session is finalized");
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let finalize = {
            let app = app.clone();
            async move { app.state::<SessionManager>().finalize_for_exit(&app).await }
        };
        if !finish_within(EXIT_FINALIZE_TIMEOUT, finalize).await {
            log::warn!(
                "listen session did not finalize within {EXIT_FINALIZE_TIMEOUT:?}; \
                 exiting anyway, the meeting stays in progress"
            );
        }
        EXIT_FINALIZE_DONE.store(true, Ordering::SeqCst);
        app.exit(code.unwrap_or(0));
    });
    true
}

/// Runs `work` on its own runtime task and waits at most `limit` for it;
/// returns whether it finished. The separate task is what makes the limit
/// hard: the streaming finalize blocks its thread on a synchronous reply,
/// which a `timeout` around the same future could not interrupt.
async fn finish_within<F>(limit: Duration, work: F) -> bool
where
    F: Future<Output = ()> + Send + 'static,
{
    tokio::time::timeout(limit, tauri::async_runtime::spawn(work))
        .await
        .is_ok()
}

/// Lecture chapter tracking (FR-8): leading speech is chapter 1 and every
/// chapter-boundary marker from the pipeline (>= 2 s of silence) starts the
/// next one; following speech segments carry a `chapter_title` like "第 3 章".
struct ChapterTracker {
    /// Current chapter number; speech after the Nth marker is chapter N + 1.
    chapter: u32,
    /// Leading silence before any speech must not bump the chapter count.
    seen_speech: bool,
}

/// Per-mode segment handling before buffering (FR-8/9).
enum SegmentSink {
    /// Meeting/Dictation: chapter markers are dropped, text passes through.
    Plain,
    /// Lecture: chapter markers advance the chapter; speech gets a title.
    Lecture(ChapterTracker),
}

impl SegmentSink {
    fn new(mode: SessionMode) -> Self {
        match mode {
            SessionMode::Lecture => Self::Lecture(ChapterTracker {
                chapter: 1,
                seen_speech: false,
            }),
            _ => Self::Plain,
        }
    }

    /// Returns the segment to store, or None when it must be dropped.
    fn accept(&mut self, segment: TranscriptSegment) -> Option<SessionSegment> {
        if segment.chapter_boundary {
            // Chapter marker (empty text, not final): consumed, never stored.
            if let Self::Lecture(t) = self {
                if t.seen_speech {
                    t.chapter += 1;
                }
            }
            return None;
        }
        // A final transcript is never empty from the pipeline, but an ASR
        // glitch must not become an empty DB row either.
        if segment.text.is_empty() {
            return None;
        }
        let mut out = SessionSegment {
            track_id: segment.track_id,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            text: segment.text,
            chapter_title: None,
        };
        if let Self::Lecture(t) = self {
            t.seen_speech = true;
            out.chapter_title = Some(format!("第 {} 章", t.chapter));
        }
        Some(out)
    }
}

/// Meeting mode only (FR-8/9: lecture and dictation have no speaker
/// concept): start the UIA observer and collect its `SpeakerEvent`s.
/// Both tasks run until `stop`/`cancel` aborts them; aborting the
/// collector drops the receiver, which makes the observer worker exit.
fn spawn_observer_tasks(
    observer: Option<&Arc<dyn MeetingObserver>>,
    mode: SessionMode,
    process_id: Option<u32>,
    events: Arc<AsyncMutex<Vec<SpeakerEvent>>>,
    mic_gate: Option<Arc<MicGate>>,
    far_end: Option<Arc<FarEndActivity>>,
    side_tap: Arc<Mutex<Option<SideTap>>>,
    app: Option<AppHandle>,
    live_identity: Option<Arc<SpeakerIdentity>>,
    storage: Arc<StorageManager>,
    meeting_id: i64,
) -> Vec<tokio::task::JoinHandle<()>> {
    let observer = observer.zip(process_id);
    if mode != SessionMode::Meeting || (observer.is_none() && live_identity.is_none()) {
        return Vec::new();
    }
    let (event_tx, mut event_rx) =
        mpsc::channel::<SpeakerEvent>(SPEAKER_EVENT_CHANNEL_CAPACITY);
    let collector = tokio::spawn({
        let events = Arc::clone(&events);
        async move {
            // Currently unmuted participants; `live_speaker` picks the live
            // talker from them under the persisted attribution's rules.
            let mut unmuted: Vec<String> = Vec::new();
            let mut highlighted = std::collections::BTreeMap::<String, Instant>::new();
            let mut emitted: Option<String> = None;
            // The local user's own tile name, once seen: with far-end
            // activity the label names them while the meeting app is quiet.
            let mut self_name: Option<String> = None;
            // Last known mic state of the self tile (None until first seen);
            // drives the auto mic gate below on transitions only.
            let mut self_mic_open: Option<bool> = None;
            let mut tick = tokio::time::interval(LIVE_LABEL_TICK);
            let mut last_probe = None;
            let mut receiving = true;
            loop {
                tokio::select! {
                    received = event_rx.recv(), if receiving => {
                        let Some(event) = received else {
                            if live_identity.is_none() { break; }
                            receiving = false;
                            continue;
                        };
                        events.lock().await.push(event.clone());
                        match event.signal {
                            SpeakerSignal::ActiveSpeaker if event.is_speaking => {
                                highlighted.insert(event.speaker_name.clone(), Instant::now());
                            }
                            SpeakerSignal::ActiveSpeaker => { highlighted.remove(&event.speaker_name); }
                            SpeakerSignal::Microphone => {
                                unmuted.retain(|n| n != &event.speaker_name);
                                if event.is_speaking { unmuted.push(event.speaker_name.clone()); }
                            }
                        }
                        if event.is_self {
                            self_name = Some(event.speaker_name.clone());
                        }
                        // Auto mic gate (mixed sessions): the self tile's
                        // mic token is the only local signal of the meeting
                        // app's in-app mute. A mute auto-suspends the mic
                        // track; an unmute resumes it — but a manual toggle
                        // always wins over the auto path.
                        if event.is_self && event.signal == SpeakerSignal::Microphone {
                            if let Some(gate) = &mic_gate {
                                let open = event.is_speaking;
                                if self_mic_open != Some(open) {
                                    self_mic_open = Some(open);
                                    if !open && !gate.is_closed() {
                                        gate.set(true, true);
                                        if let Some(app) = &app {
                                            let _ = ListenMicGateEvent {
                                                gated: true,
                                                auto_suspended: true,
                                            }
                                            .emit(app);
                                        }
                                    } else if open && gate.is_closed() && gate.is_auto() {
                                        gate.set(false, false);
                                        if let Some(app) = &app {
                                            let _ = ListenMicGateEvent {
                                                gated: false,
                                                auto_suspended: false,
                                            }
                                            .emit(app);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // The far-end side of the voice changes without any UIA
                    // event, so the label is re-evaluated on a tick too.
                    _ = tick.tick() => {}
                }
                // Live side activity (task 2.4): the tap answers per side;
                // the far side merges with the render session meters (D2:
                // either reporting voice means far-end voice, a source
                // without evidence never overrules the other).
                let tap_now = |side: Side| {
                    side_tap
                        .lock()
                        .expect("side tap slot poisoned")
                        .as_ref()
                        .and_then(|tap| tap.active_at(side, Instant::now()))
                };
                let tap_far = tap_now(Side::Far);
                let meter_far = far_end.as_ref().and_then(|f| f.active_at(Instant::now()));
                let far_end_now = if tap_far == Some(true) || meter_far == Some(true) {
                    Some(true)
                } else {
                    tap_far.or(meter_far)
                };
                let near_now = tap_now(Side::Near);
                let voice_name = live_identity.as_ref()
                    .filter(|engine| far_end_now == Some(true) && !engine.is_shedding())
                    .and_then(|engine| {
                        let now = Instant::now();
                        if last_probe.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(500)) {
                            last_probe = Some(now);
                            let pcm = side_tap.lock().expect("side tap slot poisoned").as_ref()
                                .and_then(|tap| tap.probe_samples(Side::Far, now));
                            if let Some(samples) = pcm {
                                engine.probe_live(ProbeRequest { side: Side::Far, samples });
                            }
                        }
                        let label = engine.live_label(Side::Far)?;
                        let key = label.cluster_key?;
                        Some(storage.meeting_speaker(meeting_id, &key).map(|c| c.display_name)
                            .unwrap_or(format!("Speaker {}", label.display_index?)))
                    });
                highlighted.retain(|_, seen| seen.elapsed() < Duration::from_millis(speaker::HIGHLIGHT_TTL_MS));
                let mut remote = highlighted.keys().filter(|name| Some(*name) != self_name.as_ref());
                let explicit = remote.next().filter(|_| remote.next().is_none() && far_end_now == Some(true));
                let active = explicit.cloned().or(voice_name).or_else(|| speaker::live_speaker(
                    &unmuted,
                    self_name.as_deref(),
                    far_end_now,
                    near_now,
                ));
                if active != emitted {
                    log::debug!("live speaker label: {active:?}");
                    emitted = active.clone();
                    if let Some(app) = &app {
                        let _ = ListenSpeakerActiveEvent { speaker: active }.emit(app);
                    }
                }
            }
        }
    });
    let mut tasks = vec![collector];
    if let Some((observer, process_id)) = observer {
        let observer = Arc::clone(observer);
        tasks.push(tokio::spawn(async move {
            if let Err(e) = observer.observe(process_id, event_tx).await {
                log::warn!("listen meeting observer stopped: {e:#}");
            }
        }));
    }
    tasks
}

/// Modes that run the speaker-identity engine: live Meeting and the offline
/// file Import (both attribute a far-side voice to `Speaker N`). Lecture and
/// Dictation have no speaker concept.
fn mode_supports_attribution(mode: SessionMode) -> bool {
    matches!(mode, SessionMode::Meeting | SessionMode::Import)
}

/// Builds the speaker-identity engine for a session whose mode supports
/// attribution (design D10, task 4.5). Returns `None` for the other modes,
/// the `off` setting, app-less (test) sessions, or when the bundled model
/// fails to load or self-check — the session then behaves exactly like `off`
/// (design D9; the automatic fallback and user notice is task 4.6).
fn build_identity(app: Option<&AppHandle>, mode: SessionMode, attribution: SpeakerAttributionMode) -> Option<SpeakerIdentity> {
    let app = app.filter(|_| mode_supports_attribution(mode))?;
    if attribution == SpeakerAttributionMode::Off {
        return None;
    }
    let loaded = app
        .path()
        .resolve(
            "resources/models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
            tauri::path::BaseDirectory::Resource,
        )
        .map_err(|e| format!("resolve speaker model path: {e}"))
        .and_then(|path| CampplusEmbedder::load(&path));
    match loaded {
        Ok(embedder) => Some(SpeakerIdentity::spawn(
            IdentityConfig::new(FAR_SOFT_CAP),
            Box::new(embedder),
        )),
        Err(e) => {
            log::warn!("speaker identity disabled ({e}); attribution falls back to UIA");
            // Tell the user (spec 运行模式与自动退回): the model is missing or
            // failed its self-check, so attribution stays off all session.
            let _ = ListenSpeakerAttributionEvent {
                active: false,
                reason: Some(ATTRIBUTION_MODEL_REASON.to_string()),
            }
            .emit(app);
            None
        }
    }
}

/// Builds one committed line's speaker-identity request (design D4). The
/// shares pick the side, the raw ring supplies both sides' samples over the
/// margin-widened range. Shares mirror `build_segment_input`: the far side
/// prefers the render session meters and falls back to the tap, the near side
/// exists only in the tap. Shared with the offline replay harness (task 5.1)
/// so replayed lines use the exact live rules.
pub(crate) fn line_request(
    tap: &SideTap,
    far_end: Option<&FarEndActivity>,
    segment: &SessionSegment,
) -> LineRequest {
    let share_start = segment.start_ms.saturating_sub(SIDE_MARGIN_MS);
    let share_end = segment.end_ms.saturating_add(SIDE_MARGIN_MS);
    // Text timestamps lag the speech (design D4): widen before slicing.
    let audio_start = segment.start_ms.saturating_sub(LINE_PRE_MARGIN_MS);
    let audio_end = segment.end_ms.saturating_add(LINE_POST_MARGIN_MS);
    LineRequest {
        start_ms: segment.start_ms,
        end_ms: segment.end_ms,
        far_share: far_end
            .and_then(|f| f.share(share_start, share_end))
            .or_else(|| tap.share(Side::Far, share_start, share_end)),
        near_share: tap.share(Side::Near, share_start, share_end),
        near_samples: tap.voiced_slice(Side::Near, audio_start, audio_end),
        far_samples: tap.voiced_slice(Side::Far, audio_start, audio_end),
    }
}

/// Shared segment-to-storage mapping (design §Storage Operations): rebase
/// relative capture timestamps onto the wall clock, attribute the speaker
/// from the UIA timeline (far-end side first, then Duration Winner, FR-5)
/// with Unknown Speaker fallback (P4), and carry overlap state and chapter
/// title. Returns the persist input plus the winner's display name for the
/// live transcript event. Used by both the live collector and the stop-time
/// retries so incremental and final writes cannot diverge.
fn build_segment_input(
    segment: &SessionSegment,
    timeline: &SpeakerTimeline,
    far_end: Option<&FarEndActivity>,
    side_tap: Option<&SideTap>,
    started_at: i64,
) -> (SegmentInput, Option<String>) {
    // Line-level side attribution (spec 2.4): both shares are counted over
    // the margin-stretched span so a speaker crossing the segment boundary
    // still weighs in. The far side prefers the render session meters and
    // falls back to the tap; the near side only exists in the tap.
    let tap_start = segment.start_ms.saturating_sub(SIDE_MARGIN_MS);
    let tap_end = segment.end_ms.saturating_add(SIDE_MARGIN_MS);
    let far_end_share = far_end
        .and_then(|f| f.share(tap_start, tap_end))
        .or_else(|| side_tap.and_then(|t| t.share(Side::Far, tap_start, tap_end)));
    let near_share = side_tap.and_then(|t| t.share(Side::Near, tap_start, tap_end));
    let attr = speaker::attribute_segment(
        segment.start_ms,
        segment.end_ms,
        timeline,
        far_end_share,
        near_share,
    );
    if far_end_share.is_some() || near_share.is_some() {
        log::debug!(
            "speaker attribution: {}-{} ms far_share={far_end_share:?} near_share={near_share:?} -> {:?}",
            segment.start_ms,
            segment.end_ms,
            attr.speaker_name
        );
    }
    let input = SegmentInput {
        speaker_id: None,
        start_ms: started_at + segment.start_ms as i64,
        end_ms: started_at + segment.end_ms as i64,
        text: segment.text.clone(),
        chapter_title: segment.chapter_title.clone(),
        is_overlapping: attr.is_overlapping,
    };
    (input, attr.speaker_name)
}

fn uia_speaker_id(storage: &StorageManager, name: Option<&str>) -> i64 {
    name.and_then(|name| storage.ensure_speaker(name).map_err(|e| {
        log::warn!("speaker lookup failed for {name:?}: {e:#}");
    }).ok()).unwrap_or_else(|| storage.unknown_speaker_id())
}

/// Maximum session-relative pause between a persisted row's end and a
/// continuation's start that still merges into the same row. Below the
/// 2 s chapter threshold: the 12 s forced cut continues with ~zero gap and
/// endpoint cuts (450 ms + VAD hangover) land well under it, so one
/// speaker's turn stays one semantic unit; a longer pause or a speaker
/// change starts a new row.
const SEGMENT_MERGE_GAP_MS: u64 = 2000;

/// Maximum combined length of a known speaker's merged transcript row.
const MAX_MERGED_ROW_CHARS: usize = 200;

/// Merge state of the newest persisted row, tracked by the live collector
/// so a same-speaker continuation extends that row instead of appending a
/// fragmented twin (VAD cuts sentences mid-turn; merging restores them).
#[derive(Clone)]
struct MergeState {
    /// DB row the next continuation is merged into.
    row_id: i64,
    track_id: TrackId,
    /// Speaker identity used by `accepts` merge checks; `unknown` for
    /// unattributed rows.
    speaker_id: i64,
    /// Speaker id as actually stored on the DB row (`None` for unnamed
    /// clusters), mirrored into correction snapshots so their conditional
    /// UPDATE can match the row.
    row_speaker_id: Option<i64>,
    cluster_key: Option<String>,
    chapter_title: Option<String>,
    /// Session-relative span of the merged unit (the row keeps wall-clock
    /// ms; the live event and gap checks run on relative ms, P1).
    start_ms: u64,
    end_ms: u64,
    /// Wall-clock span as stored on the DB row, mirrored into correction
    /// snapshots so their conditional UPDATE can match the row as it is
    /// on disk.
    row_start_ms: i64,
    row_end_ms: i64,
    /// Merged text so far, mirrored into the live event on every extension.
    text: String,
}

impl MergeState {
    /// Whether `segment` (already attributed into `input`) continues this
    /// row: same track, same speaker identity, same chapter, a forward-only
    /// start within the gap threshold, and room left under the row cap.
    fn accepts(&self, segment: &SessionSegment, input: &SegmentInput, unknown_speaker_id: i64, key: Option<&str>) -> bool {
        let same_speaker = self.cluster_key.as_deref() == key
            && (key.is_some() || (self.speaker_id != unknown_speaker_id
                && input.speaker_id == Some(self.speaker_id)));
        segment.start_ms >= self.end_ms
            && segment.start_ms - self.end_ms <= SEGMENT_MERGE_GAP_MS
            && segment.track_id == self.track_id
            && same_speaker
            && input.chapter_title == self.chapter_title
            && self.text.chars().count() + segment.text.chars().count() <= MAX_MERGED_ROW_CHARS
    }
}

/// Hands the currently open paragraph to the background correction queue
/// and closes the merge state. Only called where the breaker seals a
/// paragraph, so the queue always exists with it. The snapshot mirrors the
/// stored row exactly: the queue's conditional UPDATE can only land while
/// nothing about the row changed since this moment (design decision 4).
fn seal_for_correction(queue: Option<&CorrectionQueue>, last: &mut Option<MergeState>) {
    if let (Some(queue), Some(state)) = (queue, last.take()) {
        queue.enqueue(SealedParagraph {
            row_id: state.row_id,
            speaker_id: state.row_speaker_id,
            start_ms: state.row_start_ms,
            end_ms: state.row_end_ms,
            text: state.text.clone(),
        });
    }
}

/// Spawns the collector task: consumes final pipeline events, persists each
/// accepted segment immediately (FR-2) and keeps only failed appends in the
/// in-memory retry buffer until stop re-persists them. Runs until the
/// pipeline closes its event channel (`stop` drains the pipeline). Pausing
/// does not touch the collector, so audio accepted before the pause still
/// lands (FR-3).
#[allow(clippy::too_many_arguments)]
fn spawn_collector(
    app: Option<AppHandle>,
    mode: SessionMode,
    storage: Arc<StorageManager>,
    meeting_id: i64,
    started_at: i64,
    segments: Arc<AsyncMutex<CollectorRetry>>,
    speaker_events: Arc<AsyncMutex<Vec<SpeakerEvent>>>,
    far_end: Option<Arc<FarEndActivity>>,
    side_tap: Arc<Mutex<Option<SideTap>>>,
    identity: Option<Arc<SpeakerIdentity>>,
    attribution_mode: SpeakerAttributionMode,
    line_wait: Duration,
    import_pacer: Option<Arc<super::import::ImportPacer>>,
    mut pipeline_rx: mpsc::Receiver<PipelineEvent>,
    mut breaker: Option<ParagraphBreaker>,
    correction_queue: Option<CorrectionQueue>,
    mut seal_rx: watch::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    let unknown_id = storage.unknown_speaker_id();
    tokio::spawn(async move {
        let mut sink = SegmentSink::new(mode);
        // Newest persisted row; same-speaker continuations extend it.
        let mut last: Option<MergeState> = None;
        // Last attribution availability already reported (spec 运行模式与自动
        // 退回): only transitions broadcast, so the user sees one notice.
        let mut attribution_available = true;
        let mut voice = VoiceRows::new(Arc::clone(&storage), meeting_id, started_at, app.clone());
        let on = identity.is_some() && attribution_mode == SpeakerAttributionMode::On;
        let mut tick = tokio::time::interval(LIVE_LABEL_TICK);
        let mut naming_tick = tokio::time::interval(AUTO_NAME_TICK);
        // Newest segment end seen (session-relative): where open mic spans are cut when
        // the clusters are scored against the UIA mic state.
        let mut newest_end_ms = 0u64;
        // A resume asked for a paragraph seal (design decision 4). It is
        // applied only after every line produced before the pause has been
        // absorbed, so the trailing lines join the paragraph they belong to
        // and the first line after the resume starts a fresh row.
        let mut seal_pending = false;
        loop {
            let event = tokio::select! {
                next = pipeline_rx.recv() => match next { Some(event) => event, None => break },
                // The seal sender lives in the session slot; its drop at
                // stop/cancel surfaces as an Err, which is fine to treat as
                // a seal request — the paragraph being open at stop is
                // sealed right after the loop anyway.
                _ = seal_rx.changed() => {
                    seal_pending = true;
                    continue;
                }
                _ = tick.tick(), if on => {
                    if let Some(engine) = &identity {
                        voice.drain(engine, &mut last);
                    }
                    // The 10 s paragraph deadline closes exactly once: once
                    // closed nothing is open, so a racing tick is a no-op.
                    if breaker.as_mut().is_some_and(|b| b.close_overdue(Instant::now())) {
                        seal_for_correction(correction_queue.as_ref(), &mut last);
                    }
                    continue;
                }
                _ = naming_tick.tick(), if on => {
                    // Cross-meeting recognition runs from the first tick: a voice
                    // that matches a stored profile is named without waiting for the
                    // UIA warm-up (design D4/D5). The live voiceprints are
                    // persisted first, so naming a cluster mid-meeting enrolls that
                    // voice right away instead of at stop (design D1).
                    if let Some(engine) = &identity {
                        auto_names::persist_live_centroids(&storage, meeting_id, |key| {
                            engine.cluster_centroid(Side::Far, key)
                        });
                        auto_names::bind_profile_matches(&storage, app.as_ref(), meeting_id, |key| {
                            engine.cluster_centroid(Side::Far, key)
                        });
                    }
                    if newest_end_ms >= AUTO_NAME_WARMUP_MS {
                        let events = speaker_events.lock().await.clone();
                        auto_names::run(&storage, app.as_ref(), meeting_id, &events, newest_end_ms);
                    }
                    continue;
                }
            };
            match event {
                PipelineEvent::Transcript(segment) => {
                    newest_end_ms = newest_end_ms.max(segment.end_ms);
                    // Import pacing: this line's samples are sliced from the
                    // side-tap ring just below, so release the feed to run
                    // ahead again while the pipeline's lag stays inside that
                    // ring. Advancing here (before `sink.accept`) also covers
                    // rows merged away below, keeping the head monotonic.
                    if let Some(pacer) = &import_pacer {
                        pacer.advance(segment.end_ms);
                    }
                    if let Some(segment) = sink.accept(segment) {
                        // Attribution uses the speaker events received so
                        // far; a stop-time retry rebuilds with the final
                        // timeline through the same shared helper.
                        let events = speaker_events.lock().await.clone();
                        let timeline = SpeakerTimeline::from_events(&events, segment.end_ms);
                        // Release the tap guard before waiting for inference.
                        let (mut input, speaker_name, request) = {
                            let slot = side_tap.lock().expect("side tap slot poisoned");
                            let (input, name) = build_segment_input(
                                &segment, &timeline, far_end.as_deref(), slot.as_ref(), started_at,
                            );
                            let request = identity.as_ref().and_then(|_| slot.as_ref())
                                .map(|tap| line_request(tap, far_end.as_deref(), &segment));
                            (input, name, request)
                        };
                        let far = request.as_ref().is_some_and(|req| dominant_side(
                            req.near_share.unwrap_or_default(), req.far_share.unwrap_or_default(),
                        ) == Some(Side::Far));
                        let ticket = identity.as_ref().and_then(|engine| {
                            request.and_then(|req| engine.shadow_line(req, speaker_name.clone()))
                        });
                        let label = ticket.and_then(|ticket| identity.as_ref()?.wait_label(ticket, line_wait));
                        let explicit = timeline.highlighted_remote(segment.start_ms, segment.end_ms);
                        let single_voice = label.as_ref().is_none_or(|l| l.pieces.windows(2)
                            .all(|p| p[0].cluster_key == p[1].cluster_key));
                        let named_by_app = explicit.is_some() && explicit == speaker_name.as_deref() && single_voice;
                        let voice_line = on && far && ticket.is_some() && !named_by_app && !segment.text.trim().is_empty();
                        if !voice_line || label.is_none() {
                            input.speaker_id = Some(uia_speaker_id(&storage, speaker_name.as_deref()));
                        }
                        if identity.is_some() && ticket.is_none() {
                            log_shadow_line(segment.start_ms, segment.end_ms, None, speaker_name.as_deref());
                        }
                        if let Some(identity) = identity.as_ref().filter(|_| !on) {
                            identity.drain_key_rewrites();
                            for (_, late) in identity.drain_backfills() {
                                log::debug!(
                                    "speaker identity (late): side={:?} cluster={} conf={:.3}",
                                    late.side,
                                    late.cluster_key,
                                    late.confidence
                                );
                            }
                            for adoption in identity.drain_adoptions() {
                                log::debug!(
                                    "speaker identity (adopt): {}-{} ms side={:?} cluster={} (adopted from a later line)",
                                    adoption.start_ms,
                                    adoption.end_ms,
                                    adoption.label.side,
                                    adoption.label.cluster_key
                                );
                            }
                        }
                        // Report a backlog fallback and its recovery (spec
                        // 运行模式与自动退回): lines shed to UIA while the
                        // embedding queue is backed up past the limit, and
                        // attribution resumes once the backlog clears.
                        if let Some(identity) = identity.as_ref() {
                            let available = !identity.is_shedding();
                            if available != attribution_available {
                                attribution_available = available;
                                if let Some(app) = &app {
                                    let _ = ListenSpeakerAttributionEvent {
                                        active: available,
                                        reason: (!available)
                                            .then(|| ATTRIBUTION_BACKLOG_REASON.to_string()),
                                    }
                                    .emit(app);
                                }
                                log::warn!(
                                    "speaker attribution paused/resumed: embedding backlog {}",
                                    if available { "cleared" } else { "over 5 s" }
                                );
                            }
                        }
                        if voice_line {
                            voice.collect_rewrites(identity.as_ref().unwrap());
                            // The same paragraph breaker as the plain path
                            // (design decision 1); the voiceprint identity is
                            // the label's tail cluster key. A pause or
                            // identity close runs before the write so the
                            // line starts a fresh paragraph.
                            let mut close = false;
                            if let Some(b) = breaker.as_mut() {
                                let key = label.as_ref().and_then(|l| l.pieces.last())
                                    .map(|p| SpeakerKey::Cluster(p.cluster_key.clone()))
                                    .unwrap_or(SpeakerKey::Unknown);
                                close = b.on_line(
                                    Instant::now(), segment.track_id,
                                    segment.chapter_title.as_deref(), key, segment.start_ms,
                                );
                            }
                            if close {
                                seal_for_correction(correction_queue.as_ref(), &mut last);
                            }
                            // Capture the closing-line data before accept
                            // moves the segment; the full-paragraph close
                            // runs after the write (after_write contract),
                            // so only the next line starts a fresh row.
                            let closing_text = segment.text.clone();
                            let closing_end_ms = segment.end_ms;
                            voice.accept(segment, input, speaker_name, label, &mut last);
                            voice.drain(identity.as_ref().unwrap(), &mut last);
                            if breaker
                                .as_mut()
                                .is_some_and(|b| b.after_write(&closing_text, closing_end_ms))
                            {
                                seal_for_correction(correction_queue.as_ref(), &mut last);
                            }
                            continue;
                        }
                        // The same paragraph breaker as the voiceprint path
                        // (design decision 1): a pause or identity close
                        // before the write forces a fresh row; the
                        // full-paragraph close after it (below) keeps the
                        // next line from extending this paragraph, so merging
                        // never crosses a closed paragraph boundary.
                        let mut close = false;
                        if let Some(b) = breaker.as_mut() {
                            let speaker = match input.speaker_id {
                                Some(id) if id != unknown_id => SpeakerKey::Uia(id),
                                _ => SpeakerKey::Unknown,
                            };
                            close = b.on_line(
                                Instant::now(), segment.track_id,
                                input.chapter_title.as_deref(), speaker, segment.start_ms,
                            );
                        }
                        if close {
                            seal_for_correction(correction_queue.as_ref(), &mut last);
                        }
                        // Capture the closing-line data before the write
                        // branches move the segment; the full-paragraph
                        // close runs after the write (after_write contract),
                        // so only the next line starts a fresh row.
                        let closing_text = segment.text.clone();
                        let closing_end_ms = segment.end_ms;
                        match last.as_mut() {
                            Some(state) if state.accepts(&segment, &input, unknown_id, None) => {
                                // Same speaker continues the row: extend it
                                // in place (FTS follows the UPDATE trigger)
                                // and re-emit the merged unit with the row's
                                // original start_ms so UIs replace the line.
                                // CJK pieces join without a space, word
                                // scripts with one (same rule as dictation).
                                let merged_text =
                                    join_segment_texts(&[state.text.clone(), input.text.clone()]);
                                if let Err(e) = storage.merge_meeting_segment(
                                    state.row_id,
                                    &merged_text,
                                    input.end_ms,
                                ) {
                                    log::warn!(
                                        "live segment merge failed; kept for \
                                         stop-time retry: {e:#}"
                                    );
                                    segments.lock().await.legacy.push(segment);
                                } else {
                                    state.end_ms = segment.end_ms;
                                    state.text = merged_text.clone();
                                    if let Some(app) = &app {
                                        // Wall-clock ms, so the live UI shows
                                        // the same real time as the stored row.
                                        let _ = ListenTranscriptEvent {
                                            meeting_id,
                                            start_ms: started_at + state.start_ms as i64,
                                            end_ms: started_at + segment.end_ms as i64,
                                            text: merged_text,
                                            speaker: speaker_name.clone(),
                                            // The caption already has a stable
                                            // row; corrections address it by id.
                                            segment_id: Some(state.row_id),
                                        }
                                        .emit(app);
                                    }
                                }
                            }
                            _ => {
                                // A failed append is a data-loss boundary
                                // (design §Failure Policy): the segment
                                // stays in the retry buffer and the row
                                // stays active.
                                match storage.append_meeting_segment(meeting_id, &input) {
                                    Ok(row_id) => {
                                        if let Some(app) = &app {
                                            // Live transcript for the session
                                            // UI (best effort; the database
                                            // row is the source of truth).
                                            // Emitted with the same wall-clock
                                            // ms as the persisted row.
                                            let _ = ListenTranscriptEvent {
                                                meeting_id,
                                                start_ms: started_at + segment.start_ms as i64,
                                                end_ms: started_at + segment.end_ms as i64,
                                                text: input.text.clone(),
                                                speaker: speaker_name.clone(),
                                                segment_id: Some(row_id),
                                            }
                                            .emit(app);
                                        }
                                        last = Some(MergeState {
                                            row_id,
                                            cluster_key: None,
                                            track_id: segment.track_id,
                                            speaker_id: input
                                                .speaker_id
                                                .unwrap_or(unknown_id),
                                            row_speaker_id: input.speaker_id,
                                            chapter_title: input.chapter_title.clone(),
                                            start_ms: segment.start_ms,
                                            end_ms: segment.end_ms,
                                            row_start_ms: input.start_ms,
                                            row_end_ms: input.end_ms,
                                            text: input.text,
                                        });
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "live segment append failed; kept for \
                                             stop-time retry: {e:#}"
                                        );
                                        segments.lock().await.legacy.push(segment);
                                    }
                                }
                            }
                        }
                        // The line that fills the paragraph belongs to it
                        // (after_write contract); only the next line starts
                        // a fresh row.
                        if breaker
                            .as_mut()
                            .is_some_and(|b| b.after_write(&closing_text, closing_end_ms))
                        {
                            seal_for_correction(correction_queue.as_ref(), &mut last);
                        }
                    }
                }
                PipelineEvent::Failed(failed) => {
                    // P0: the failed audio travels in the event for future
                    // retry/auditing; for now log the loss and surface it to
                    // the UI so silence is never mistaken for success.
                    log::warn!(
                        "listen segment [{}, {} ms] transcription failed \
                         (retryable={}): {}",
                        failed.start_ms,
                        failed.end_ms,
                        failed.retryable,
                        failed.error
                    );
                    if let Some(app) = &app {
                        let _ = ListenTranscriptFailed {
                            meeting_id,
                            start_ms: started_at + failed.start_ms as i64,
                            end_ms: started_at + failed.end_ms as i64,
                            error: failed.error,
                        }
                        .emit(app);
                    }
                }
            }
            // A pending resume seal applies once nothing else is queued:
            // the pause already stopped line production, so an empty
            // channel means every trailing line was absorbed. More events
            // keep the seal pending for the next round; a closed channel
            // leaves it to the stop path right after the loop.
            if seal_pending {
                match pipeline_rx.try_recv() {
                    Err(mpsc::error::TryRecvError::Empty) => {
                        seal_for_correction(correction_queue.as_ref(), &mut last);
                        seal_pending = false;
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {}
                    Ok(_) => {}
                }
            }
        }
        // The collector is done: stop drained the pipeline channel until it
        // closed, so whatever paragraph was open at stop is complete — seal
        // it for correction. Enqueueing returns immediately; the queue
        // workers drain the backlog without anyone waiting on a model
        // (design decision 4).
        seal_for_correction(correction_queue.as_ref(), &mut last);
        // Release any Import feed still pacing on a
        // head this loop will never advance again (stop/cancel mid-import).
        if let Some(pacer) = &import_pacer {
            pacer.finish();
        }
        if let Some(identity) = identity {
            let worker = Arc::clone(&identity);
            let result = tokio::task::spawn_blocking(move || worker.finish()).await.ok().flatten();
            if on {
                voice.drain(&identity, &mut last);
                voice.finish(result.as_ref());
                if voice.needs_retry() {
                    segments.lock().await.voice = Some(voice);
                }
                // Persist the meeting's voiceprints once, then teach every bound
                // speaker's profile from them (D1/D3), so later meetings can
                // match these clusters and retro-associate the recorded ones.
                if let Some(diarization) = result.as_ref() {
                    // Final naming pass (D4/D5): the last tick can be up to
                    // AUTO_NAME_TICK old and the merge at stop can move a key, so
                    // match the surviving clusters once more before persisting.
                    auto_names::bind_profile_matches(&storage, app.as_ref(), meeting_id, |key| {
                        diarization.centroid(Side::Far, key)
                    });
                    let centroids = diarization.centroids(Side::Far);
                    if let Err(e) = storage.transaction(|tx| {
                        profiles::save_meeting_centroids(tx, meeting_id, &centroids)?;
                        profiles::enroll_meeting_bindings(tx, meeting_id)
                    }) {
                        log::warn!("persisting meeting voiceprints failed: {e:#}");
                    }
                }
            }
            if let Some(result) = result {
                for side in [Side::Far, Side::Near] {
                    log::info!("speaker diarization summary: side={side:?} {}", result.side(side).summary());
                }
            }
        }
    })
}

/// Spawns the frame pump(s) for one capture epoch and returns their handles.
/// Dual-track sessions (`mix`) spawn the mixer plus ONE pump on the mixed
/// stream; single-track sessions keep one pump per capture channel (a channel
/// whose capture never started is already closed, so its pump returns
/// immediately). Every task exits on its own when the engine closes its
/// channels (pause/stop) or the pipeline rejects frames, so `resume` can
/// attach a fresh set to the still-running pipeline (FR-3/task 2.3).
fn spawn_frame_pumps(
    session_id: SessionId,
    input: mpsc::Sender<ExternalAudioFrame>,
    mix: bool,
    mic_gate: Option<Arc<MicGate>>,
    tap_tx: std::sync::mpsc::SyncSender<MixerTapFrame>,
    loopback_rx: mpsc::Receiver<AudioChunk>,
    mic_rx: mpsc::Receiver<AudioChunk>,
    recorder: Option<Arc<AudioRecorder>>,
) -> Vec<tokio::task::JoinHandle<()>> {
    if mix {
        // Align and sum both tracks into ONE stream before the pipeline
        // (FR1), so the serial ASR engine only queues one stream's segments.
        let (mixed_tx, mixed_rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
        return vec![
            tokio::spawn(mix_tracks(loopback_rx, mic_rx, mixed_tx, mic_gate, tap_tx)),
            tokio::spawn(pump_track(TrackId::Mixed, session_id, mixed_rx, input, recorder)),
        ];
    }
    // Single-live-track sessions: only one channel ever delivers, the other
    // pump returns immediately, so both can share the recorder handle.
    vec![
        tokio::spawn(pump_track(
            TrackId::Loopback,
            session_id,
            loopback_rx,
            input.clone(),
            recorder.clone(),
        )),
        tokio::spawn(pump_track(TrackId::Mic, session_id, mic_rx, input, recorder)),
    ]
}

/// Runs the dual-track mixer: consumes both capture channels and emits one
/// mixed 16 kHz mono `AudioChunk` stream (FR1). Exits once both capture
/// channels close (pause/stop), draining the mixer tail first. A track whose
/// channel closes is reported to the mixer so the survivor passes through
/// untouched (FR4).
async fn mix_tracks(
    mut loopback_rx: mpsc::Receiver<AudioChunk>,
    mut mic_rx: mpsc::Receiver<AudioChunk>,
    out: mpsc::Sender<AudioChunk>,
    mic_gate: Option<Arc<MicGate>>,
    tap_tx: std::sync::mpsc::SyncSender<MixerTapFrame>,
) {
    let mut mixer = TrackMixer::new();
    // Mirror every mixed span to this epoch's side-tap worker (D3). The
    // mixer absorbs a dead receiver (no side tap for this session kind) via
    // its `tap_dropped` counter.
    mixer.set_tap(tap_tx);
    let mut loopback_open = true;
    let mut mic_open = true;
    let mut last_stats_log = Instant::now();
    while loopback_open || mic_open {
        let emitted = tokio::select! {
            chunk = loopback_rx.recv(), if loopback_open => match chunk {
                Some(chunk) => mixer.push(TrackId::Loopback, &chunk),
                None => {
                    loopback_open = false;
                    mixer.track_ended(TrackId::Loopback)
                }
            },
            chunk = mic_rx.recv(), if mic_open => match chunk {
                // Gated: drop mic chunks at the mix entry. The mixer's
                // stall grace + re-anchor treat the gap like a normal
                // track stall, so the survivor passes through untouched.
                Some(chunk) if mic_gate.as_ref().is_some_and(|g| g.is_closed()) => Vec::new(),
                Some(chunk) => mixer.push(TrackId::Mic, &chunk),
                None => {
                    mic_open = false;
                    mixer.track_ended(TrackId::Mic)
                }
            },
        };
        if last_stats_log.elapsed() >= MIXER_STATS_LOG_INTERVAL {
            log::debug!("listen mixer: {}", mixer.stats());
            last_stats_log = Instant::now();
        }
        for chunk in emitted {
            if out.send(chunk).await.is_err() {
                return; // pipeline input closed (session stopped)
            }
        }
    }
    for chunk in mixer.flush() {
        if out.send(chunk).await.is_err() {
            return;
        }
    }
}

/// Converts raw `AudioChunk`s from one capture stream into pipeline frames.
/// Exits when the engine closes the channel (engine stopped) or the session
/// closed its input (`send` fails). Never drops audio: the channel
/// applies backpressure instead.
async fn pump_track(
    track: TrackId,
    session_id: SessionId,
    mut rx: mpsc::Receiver<AudioChunk>,
    input: mpsc::Sender<ExternalAudioFrame>,
    recorder: Option<Arc<AudioRecorder>>,
) {
    while let Some(chunk) = rx.recv().await {
        // Tap every captured chunk into the session recording (mixed sessions
        // tap the mixed stream here; single-track sessions tap their one live
        // track). The recorder downmixes/resamples on its own worker thread.
        if let Some(recorder) = &recorder {
            recorder.push(&chunk);
        }
        let frame = ExternalAudioFrame {
            session_id,
            track_id: track,
            capture_start_ms: chunk.capture_start_ms,
            sample_rate: chunk.sample_rate,
            channels: chunk.channels,
            pcm: chunk.pcm_data,
        };
        if input.send(frame).await.is_err() {
            break;
        }
    }
}

/// Streaming-path frame pumps: the same `TrackMixer` alignment as the mixed
/// segmented path, but the resulting 16 kHz mono stream is fed straight to the
/// shared stream worker instead of a per-session pipeline. Running the mixer
/// even for a single live track keeps both paths on one code stream — a closed
/// capture channel simply reports `track_ended` and the survivor passes
/// through untouched.
fn spawn_stream_pumps(
    router: Arc<StreamRouter>,
    mic_gate: Option<Arc<MicGate>>,
    tap_tx: std::sync::mpsc::SyncSender<MixerTapFrame>,
    loopback_rx: mpsc::Receiver<AudioChunk>,
    mic_rx: mpsc::Receiver<AudioChunk>,
    recorder: Option<Arc<AudioRecorder>>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let (mixed_tx, mixed_rx) = mpsc::channel(TRACK_CHANNEL_CAPACITY);
    vec![
        tokio::spawn(mix_tracks(loopback_rx, mic_rx, mixed_tx, mic_gate, tap_tx)),
        tokio::spawn(feed_stream(mixed_rx, router, recorder)),
    ]
}

/// Spawns this capture epoch's side-tap worker into the shared slot and
/// returns the sender end of its tap channel for the mixer (D3). Without
/// mixing there is no per-side signal, so no worker is spawned: the mixer
/// taps a channel whose receiver is already dropped and its `tap_dropped`
/// counter absorbs the failed sends.
fn spawn_side_tap(
    slot: &Arc<Mutex<Option<SideTap>>>,
    vad_factory: &VadFactory,
    mix: bool,
) -> std::sync::mpsc::SyncSender<MixerTapFrame> {
    let (tap_tx, tap_rx) = std::sync::mpsc::sync_channel(TAP_CHANNEL_FRAMES);
    if mix {
        // Bridge the pipeline VAD factory (fallible, Arc) into the side
        // tap's per-detector factory: a detector load failure just disables
        // span detection for that side (D1).
        let factory: super::side_tap::VadFactory = {
            let vad_factory = Arc::clone(vad_factory);
            Box::new(move || vad_factory().ok())
        };
        *slot.lock().expect("side tap slot poisoned") = Some(SideTap::spawn(tap_rx, factory));
    }
    tap_tx
}

/// Forwards mixed 16 kHz mono chunks to the live stream worker. Exits when the
/// engine closes the capture channels (pause/stop).
async fn feed_stream(
    mut mixed_rx: mpsc::Receiver<AudioChunk>,
    router: Arc<StreamRouter>,
    recorder: Option<Arc<AudioRecorder>>,
) {
    while let Some(chunk) = mixed_rx.recv().await {
        if let Some(recorder) = &recorder {
            recorder.push(&chunk);
        }
        router.feed(&chunk.pcm_data);
    }
}

/// Bridges the stream worker's committed lines into the session's pipeline
/// event channel, applying the same per-segment post-processing the VAD
/// pipeline would. Each line carries its own end, so it is forwarded as soon
/// as it arrives; using the next line's start instead would stretch a line
/// over the following pause and hide that pause from the collector's merge gap.
fn spawn_stream_bridge(
    mut lines_rx: mpsc::UnboundedReceiver<StreamCommittedLine>,
    pipeline_tx: mpsc::Sender<PipelineEvent>,
    post_processor: Option<PostProcessor>,
) -> tokio::task::JoinHandle<()> {
    // The streaming path has no per-session pipeline, so it mints its own id
    // for the segment stamps; the collector never reads it.
    let session_id = next_session_id();
    tokio::spawn(async move {
        while let Some(line) = lines_rx.recv().await {
            let end_ms = line.audio_ms.max(line.start_ms);
            emit_stream_segment(&pipeline_tx, &post_processor, session_id, line, end_ms).await;
        }
        // The channel closes both on a normal stop (worker finalized, stop
        // awaits this task) and on an unexpected worker death; the worker's own
        // exit-reason/panic log tells which. Kept as a timeline marker so a
        // dead stream is visible downstream of the transcription manager.
        log::debug!("stream line bridge: committed-line channel closed");
    })
}

/// Post-processes one committed line (same failure policy as the pipeline: a
/// failed pass keeps the raw text) and hands it to the collector as a final
/// transcript segment, so every downstream stage runs unchanged.
async fn emit_stream_segment(
    pipeline_tx: &mpsc::Sender<PipelineEvent>,
    post_processor: &Option<PostProcessor>,
    session_id: SessionId,
    line: StreamCommittedLine,
    end_ms: u64,
) {
    let text = match post_processor {
        Some(processor) => match processor(line.text.clone()).await {
            Ok(processed) => processed,
            Err(e) => {
                log::warn!("listen stream post-processing failed; keeping raw text: {e:#}");
                line.text
            }
        },
        None => line.text,
    };
    if text.is_empty() {
        return;
    }
    let segment = TranscriptSegment {
        session_id,
        // The session's audio is already mixed into one stream, so every mode
        // attributes its lines to the mixed timeline.
        track_id: TrackId::Mixed,
        start_ms: line.start_ms,
        end_ms: end_ms.max(line.start_ms),
        text,
        is_final: true,
        chapter_boundary: false,
    };
    let _ = pipeline_tx.send(PipelineEvent::Transcript(segment)).await;
}

#[cfg(test)]
mod tests {
    use super::{next_state, SessionEvent as Ev, SessionState as St};
    use super::{resolve_session_title, timestamp_title, SessionMode};

    fn assert_next(current: St, event: Ev, expected: St) {
        assert_eq!(next_state(current, event), Some(expected));
    }

    #[test]
    fn happy_path_meeting() {
        assert_next(St::Idle, Ev::Start, St::Recording);
        assert_next(St::Recording, Ev::Pause, St::Paused);
        assert_next(St::Paused, Ev::Resume, St::Recording);
        assert_next(St::Recording, Ev::Stop, St::Finalizing);
        assert_next(St::Finalizing, Ev::Finish, St::Done);
    }

    #[test]
    fn direct_stop_from_paused() {
        assert_next(St::Paused, Ev::Stop, St::Finalizing);
    }

    #[test]
    fn restart_from_done() {
        assert_next(St::Done, Ev::Start, St::Recording);
    }

    #[test]
    fn cancel_from_any_active_state_returns_to_idle() {
        for state in [St::Recording, St::Paused, St::Finalizing] {
            assert_eq!(next_state(state, Ev::Cancel), Some(St::Idle));
        }
    }

    #[test]
    fn illegal_transitions_are_rejected() {
        // Nothing may leave Idle except Start.
        assert_eq!(next_state(St::Idle, Ev::Pause), None);
        assert_eq!(next_state(St::Idle, Ev::Stop), None);
        assert_eq!(next_state(St::Idle, Ev::Cancel), None);
        // Recording/Paused cannot finish directly.
        assert_eq!(next_state(St::Recording, Ev::Finish), None);
        assert_eq!(next_state(St::Paused, Ev::Finish), None);
        // Paused cannot pause again.
        assert_eq!(next_state(St::Paused, Ev::Pause), None);
        // Done is terminal except for Start.
        assert_eq!(next_state(St::Done, Ev::Pause), None);
        assert_eq!(next_state(St::Done, Ev::Stop), None);
        assert_eq!(next_state(St::Done, Ev::Cancel), None);
    }

    #[test]
    fn attribution_runs_for_meeting_and_import_only() {
        use super::{SessionMode, mode_supports_attribution};
        assert!(mode_supports_attribution(SessionMode::Meeting));
        assert!(mode_supports_attribution(SessionMode::Import));
        assert!(!mode_supports_attribution(SessionMode::Lecture));
        assert!(!mode_supports_attribution(SessionMode::Dictation));
        // Storage strings stay lowercase for the `meetings.mode` column.
        assert_eq!(SessionMode::Import.as_str(), "import");
    }

    /// A Meeting takes the subject its target process exposes, trimmed.
    #[test]
    fn meeting_title_prefers_the_captured_subject() {
        let started = 1_700_000_000_000;
        assert_eq!(
            resolve_session_title(SessionMode::Meeting, Some(7), started, |pid| {
                assert_eq!(pid, 7);
                Some("  standup  ".to_string())
            }),
            "standup"
        );
    }

    /// No subject, no process id, or a blank subject all fall back to the
    /// timestamp title.
    #[test]
    fn meeting_title_falls_back_to_the_timestamp() {
        let started = 1_700_000_000_000;
        let expected = timestamp_title(started);
        assert_eq!(
            resolve_session_title(SessionMode::Meeting, Some(7), started, |_| None),
            expected
        );
        assert_eq!(
            resolve_session_title(SessionMode::Meeting, None, started, |_| panic!(
                "no process id means no lookup"
            )),
            expected
        );
        assert_eq!(
            resolve_session_title(SessionMode::Meeting, Some(7), started, |_| {
                Some("   ".to_string())
            }),
            expected
        );
    }

    /// Only a Meeting consults the process: every other mode is timestamped.
    #[test]
    fn non_meeting_modes_always_use_the_timestamp() {
        let started = 1_700_000_000_000;
        let expected = timestamp_title(started);
        for mode in [
            SessionMode::Dictation,
            SessionMode::Lecture,
            SessionMode::Import,
        ] {
            assert_eq!(
                resolve_session_title(mode, Some(7), started, |_| panic!(
                    "non-meeting modes never look up a subject"
                )),
                expected
            );
        }
    }

    /// The formatted title mirrors the row's `started_at` instant, so the
    /// title and the stored timestamp can never disagree.
    #[test]
    fn timestamp_title_formats_the_stored_instant() {
        let started = 1_700_000_000_000;
        let expected = chrono::DateTime::from_timestamp_millis(started)
            .unwrap()
            .with_timezone(&chrono::Local)
            .format("%Y-%m-%d %H:%M")
            .to_string();
        assert_eq!(timestamp_title(started), expected);
    }

    /// Session-level lifecycle tests driven by a fake capture engine (no
    /// Tauri app required): everything runs against the app-independent
    /// `*_with` cores.
    mod session_tests {
        use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use async_trait::async_trait;
        use tempfile::TempDir;
        use tokio::sync::mpsc;

        use std::time::{Duration, Instant};

        use super::super::{
            finish_within, ModelGate, SessionManager, SessionMode, SessionState, StorageManager,
        };
        use crate::adapters::{AudioCaptureEngine, AudioChunk};
        use crate::audio_toolkit::audio::{SegmentTranscriber, VadFactory};
        use crate::audio_toolkit::vad::{VadFrame, VoiceActivityDetector};

        const FAKE_PID: u32 = 4242;

        /// Capture engine fake: keeps the started channels open (like a real
        /// stream) until `stop` closes them, counts every call and can fail
        /// the mic or process start to exercise the degradation paths.
        struct FakeEngine {
            process_starts: AtomicUsize,
            device_starts: AtomicUsize,
            mic_starts: AtomicUsize,
            stops: AtomicUsize,
            last_pid: AtomicU32,
            fail_mic: AtomicBool,
            fail_process: AtomicBool,
            live: Mutex<Vec<mpsc::Sender<AudioChunk>>>,
        }

        impl FakeEngine {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    process_starts: AtomicUsize::new(0),
                    device_starts: AtomicUsize::new(0),
                    mic_starts: AtomicUsize::new(0),
                    stops: AtomicUsize::new(0),
                    last_pid: AtomicU32::new(0),
                    fail_mic: AtomicBool::new(false),
                    fail_process: AtomicBool::new(false),
                    live: Mutex::new(Vec::new()),
                })
            }

            fn start_channel(&self, tx: mpsc::Sender<AudioChunk>) {
                // One silent chunk proves the track is live; the kept sender
                // mirrors a real stream (the channel stays open until stop,
                // which is what ends the frame pumps on their own).
                self.live.lock().unwrap().push(tx.clone());
                let _ = tx.try_send(AudioChunk {
                    capture_start_ms: 0,
                    pcm_data: vec![0.0; 480],
                    sample_rate: 16_000,
                    channels: 1,
                });
            }

            /// Feeds `seconds` of 16 kHz audio into every live track. The
            /// always-speech fake VAD turns sustained input into 30 s
            /// force-cut segments (`MAX_SEGMENT_MS`), exercising the real
            /// pipeline path end to end.
            fn send_speech_seconds(&self, seconds: u64) {
                let live = self.live.lock().unwrap();
                for tx in live.iter() {
                    for s in 0..seconds {
                        let _ = tx.try_send(AudioChunk {
                            capture_start_ms: s * 1000,
                            pcm_data: vec![0.0; 16_000],
                            sample_rate: 16_000,
                            channels: 1,
                        });
                    }
                }
            }
        }

        #[async_trait]
        impl AudioCaptureEngine for FakeEngine {
            async fn start_process_capture(
                &self,
                process_id: u32,
                tx: mpsc::Sender<AudioChunk>,
            ) -> anyhow::Result<()> {
                if self.fail_process.load(Ordering::SeqCst) {
                    anyhow::bail!("process capture unavailable");
                }
                self.process_starts.fetch_add(1, Ordering::SeqCst);
                self.last_pid.store(process_id, Ordering::SeqCst);
                self.start_channel(tx);
                Ok(())
            }

            async fn start_device_capture(
                &self,
                tx: mpsc::Sender<AudioChunk>,
            ) -> anyhow::Result<()> {
                self.device_starts.fetch_add(1, Ordering::SeqCst);
                self.start_channel(tx);
                Ok(())
            }

            async fn start_mic_capture(
                &self,
                tx: mpsc::Sender<AudioChunk>,
            ) -> anyhow::Result<()> {
                if self.fail_mic.load(Ordering::SeqCst) {
                    anyhow::bail!("mic unavailable");
                }
                self.mic_starts.fetch_add(1, Ordering::SeqCst);
                self.start_channel(tx);
                Ok(())
            }

            async fn stop(&self) -> anyhow::Result<()> {
                self.stops.fetch_add(1, Ordering::SeqCst);
                // Dropping the senders closes the channels, which ends the
                // frame pumps on their own (the real engine's contract).
                self.live.lock().unwrap().clear();
                Ok(())
            }
        }

        /// Always-speech VAD: keeps the pipeline simple and deterministic.
        struct FakeVad;

        impl VoiceActivityDetector for FakeVad {
            fn push_frame<'a>(
                &'a mut self,
                frame: &'a [f32],
            ) -> anyhow::Result<VadFrame<'a>> {
                Ok(VadFrame::Speech(frame))
            }

            fn frame_samples(&self) -> usize {
                480
            }
        }

        fn manager_with(engine: &Arc<FakeEngine>) -> (SessionManager, TempDir) {
            let dir = tempfile::tempdir().unwrap();
            let storage =
                StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
            let engine: Arc<dyn AudioCaptureEngine> =
                Arc::clone(engine) as Arc<dyn AudioCaptureEngine>;
            let manager = SessionManager::new(engine, None, Arc::new(storage));
            (manager, dir)
        }

        /// Injected pipeline pieces: always-speech VAD + instant fake ASR.
        fn pipeline_deps() -> (VadFactory, SegmentTranscriber) {
            let vad_factory: VadFactory = Arc::new(|| {
                Ok(Box::new(FakeVad) as Box<dyn VoiceActivityDetector>)
            });
            let transcriber: SegmentTranscriber =
                Arc::new(|_: Vec<f32>| Ok("fake transcript".to_string()));
            (vad_factory, transcriber)
        }

        async fn start_meeting(manager: &SessionManager) {
            let (vad_factory, transcriber) = pipeline_deps();
            manager
                .start_with(
                    None,
                    SessionMode::Meeting,
                    Some(FAKE_PID),
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        #[tokio::test]
        async fn pause_resume_restarts_both_tracks_from_saved_pid() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 1);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 1);

            manager.pause_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Paused);
            assert_eq!(engine.stops.load(Ordering::SeqCst), 1);

            manager.resume_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            // Both tracks restarted from the saved source.
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.last_pid.load(Ordering::SeqCst), FAKE_PID);

            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
        }

        #[tokio::test]
        async fn hiding_overlay_preserves_session_and_resets_on_next_recording() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            manager.set_overlay_visible(false).unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            manager.pause_with().await.unwrap();
            manager.resume_with().await.unwrap();
            assert!(!manager.overlay_details().0);
            manager.set_overlay_visible(true).unwrap();
            assert!(manager.overlay_details().0);
            manager.set_overlay_visible(false).unwrap();
            manager.stop_with().await.unwrap();
            start_meeting(&manager).await;
            assert!(manager.overlay_details().0);
            manager.stop_with().await.unwrap();
        }

        #[tokio::test]
        async fn failed_resume_stays_paused() {
            // Dictation is mic-only: when the mic becomes unavailable
            // between pause and resume, `resume_with` must fail and keep
            // the session Paused (design: never claim a half-live
            // Recording). Meeting mode would degrade to loopback-only,
            // so Dictation is the right setup for this invariant.
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_dictation(&manager).await;
            manager.pause_with().await.unwrap();

            engine.fail_mic.store(true, Ordering::SeqCst);
            assert!(manager.resume_with().await.is_err());
            // Paused session kept its accurate state; the loopback track
            // (does not exist for dictation) was not rolled back because
            // none was live.
            assert_eq!(manager.state(), SessionState::Paused);

            engine.fail_mic.store(false, Ordering::SeqCst);
            manager.resume_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
        }

        #[tokio::test]
        async fn stop_from_paused_drains_to_done() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            manager.pause_with().await.unwrap();
            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
            assert_eq!(engine.stops.load(Ordering::SeqCst), 2);
        }

        #[tokio::test]
        async fn cancel_discards_and_allows_restart() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            manager.cancel_with().await;
            assert_eq!(manager.state(), SessionState::Idle);
            // The slot is free again: a fresh session can start.
            start_meeting(&manager).await;
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 2);
        }

        #[tokio::test]
        async fn double_start_is_rejected() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            let (vad_factory, transcriber) = pipeline_deps();
            assert!(manager
                .start_with(
                    None,
                    SessionMode::Meeting,
                    Some(FAKE_PID),
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None
                )
                .await
                .is_err());
            assert_eq!(manager.state(), SessionState::Recording);
        }

        /// A stopped session keeps its empty husk in the slot; a new start
        /// must reclaim it instead of failing with "already running" (the
        /// state table allows `(Done, Start)`).
        #[tokio::test]
        async fn start_after_stop_reclaims_the_done_slot() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);

            start_meeting(&manager).await;
            assert_eq!(manager.state(), SessionState::Recording);
            // The fresh session owns the capture tracks again.
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 2);
        }

        /// `stop_with` can bail out mid-finalization when accepted segments
        /// still cannot be persisted (or `complete_meeting` itself fails).
        /// In that case the slot stays `Finalizing` with an empty husk. A
        /// follow-up start must reclaim that slot (and leave the old
        /// meeting row in-progress, logged as a warning) so the user is not
        /// trapped in an eternally spinning Finalizing card.
        #[tokio::test]
        async fn start_after_failed_stop_reclaims_the_finalizing_slot() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_dictation(&manager).await;
            engine.send_speech_seconds(31);
            let meeting_id = manager.storage.list_meetings().unwrap()[0].id;

            // Break the row's foreign key so segment persistence fails:
            // stop_with enters Finalizing, tears runtime down, then bails
            // with the slot still Finalizing.
            {
                let conn = manager.storage.conn();
                conn.execute(
                    "UPDATE meetings SET id = 999999 WHERE id = ?1",
                    [meeting_id],
                )
                .unwrap();
            }
            assert!(
                manager.stop_with().await.is_err(),
                "stop must fail with a broken meeting row"
            );
            assert_eq!(manager.state(), SessionState::Finalizing);

            // Reclaim: a fresh start must succeed and re-own the capture
            // tracks (loopback + mic for meeting = two start calls each).
            start_meeting(&manager).await;
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 1);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 2);
        }

        /// Lecture keeps its hard PID gate: a missing process id must be
        /// rejected before any capture track is created and before an
        /// active session is installed.
        #[tokio::test]
        async fn lecture_requires_a_pid() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            assert!(
                manager
                    .start_with(
                        None,
                        SessionMode::Lecture,
                        None,
                        None,
                        vad_factory,
                        transcriber,
                        None,
                        None,
                        None
                    )
                    .await
                    .is_err(),
                "lecture must fail without a process id"
            );
            // No capture was touched, no active session remains and no
            // active meeting row was left behind (FR-1).
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.device_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 0);
            assert_eq!(manager.state(), SessionState::Idle);
            assert!(manager.storage.list_meetings().unwrap().is_empty());
        }

        /// A pid-less Meeting records the device mix instead of a process
        /// tree (design D2): the device loopback track starts, still paired
        /// with the best-effort mic, and pause/resume re-enters the same
        /// device path from the saved (absent) pid.
        #[tokio::test]
        async fn meeting_without_a_pid_records_the_device_mix() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            manager
                .start_with(
                    None,
                    SessionMode::Meeting,
                    None,
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.device_starts.load(Ordering::SeqCst), 1);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 1);

            manager.pause_with().await.unwrap();
            manager.resume_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            // The device track restarted from the saved pid-less state.
            assert_eq!(engine.device_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 2);
            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
        }

        /// A targeted Meeting whose process capture fails at startup degrades
        /// to the device mix instead of failing the session (design D3).
        #[tokio::test]
        async fn targeted_capture_degrades_to_the_device_mix_at_start() {
            let engine = FakeEngine::new();
            engine.fail_process.store(true, Ordering::SeqCst);
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.device_starts.load(Ordering::SeqCst), 1);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 1);
            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
        }

        /// A failing model gate (task 2.2 / FR-2, design D3) must abort the
        /// start cleanly: no capture is created, no active session remains
        /// and no active meeting row is left behind.
        #[tokio::test]
        async fn start_with_no_available_model_fails_cleanly() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            let gate: ModelGate = Arc::new(|| Err(anyhow::anyhow!("no transcription model available")));
            let result = manager
                .start_with(
                    None,
                    SessionMode::Meeting,
                    Some(FAKE_PID),
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    Some(gate),
                    None,
                )
                .await;
            assert!(result.is_err(), "start must fail when no model is available");
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 0);
            assert_eq!(manager.state(), SessionState::Idle);
            assert!(manager.storage.list_meetings().unwrap().is_empty());
        }

        /// Dictation is microphone-only: it starts with `process_id = None`
        /// and never opens the loopback track.
        #[tokio::test]
        async fn dictation_starts_without_pid() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            manager
                .start_with(
                    None,
                    SessionMode::Dictation,
                    None,
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 1);
        }

        /// Dictation with a picked target app is dual-track: the app's
        /// loopback joins the mic, and both tracks survive pause/resume
        /// from the saved pid.
        #[tokio::test]
        async fn dictation_with_pid_captures_loopback_too() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            manager
                .start_with(
                    None,
                    SessionMode::Dictation,
                    Some(FAKE_PID),
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 1);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 1);

            manager.pause_with().await.unwrap();
            manager.resume_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            // Both tracks restarted from the saved pid.
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.last_pid.load(Ordering::SeqCst), FAKE_PID);
        }

        /// Meeting is dual-track but the mic is best-effort (FR-2). A missing
        /// or broken default input device must not prevent the meeting from
        /// starting; the loopback track stays live and the session degrades
        /// to loopback-only with a warning logged by the manager. Pid-less
        /// dictation is mic-only (no loopback to fall back to), so the same
        /// mic failure is a hard error there.
        #[tokio::test]
        async fn meeting_degrades_gracefully_when_mic_unavailable() {
            let engine = FakeEngine::new();
            engine.fail_mic.store(true, Ordering::SeqCst);
            let (manager, _dir) = manager_with(&engine);

            start_meeting(&manager).await;
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 1);
            // The fake engine bails out of start_mic_capture BEFORE it
            // increments mic_starts, so the counter stays 0 here; the
            // important invariant is that the meeting still started with
            // the loopback track alone.
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 0);

            // Pid-less dictation on the same engine still fails the mic
            // check (mic-only = no fallback track to degrade to).
            let (vad_factory, transcriber) = pipeline_deps();
            assert!(
                manager
                    .start_with(
                        None,
                        SessionMode::Dictation,
                        None,
                        None,
                        vad_factory,
                        transcriber,
                        None,
                        None,
                        None,
                    )
                    .await
                    .is_err(),
                "dictation must stay mic-only and fail when no mic is available"
            );
        }

        /// A Lecture startup retains the selected PID for loopback-only
        /// capture, and resume restarts from that saved source (task 4.2).
        #[tokio::test]
        async fn lecture_retains_pid_across_pause_resume() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            manager
                .start_with(
                    None,
                    SessionMode::Lecture,
                    Some(FAKE_PID),
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 1);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 0);

            manager.pause_with().await.unwrap();
            manager.resume_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Recording);
            // Loopback restarted from the saved PID; no mic track exists.
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 2);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.last_pid.load(Ordering::SeqCst), FAKE_PID);
        }

        // ---- Active-row persistence (tasks 1.2-1.4 / 2.1-2.3) ----

        /// Dictation keeps these tests single-track, so the persisted
        /// segment count is deterministic.
        async fn start_dictation(manager: &SessionManager) {
            let (vad_factory, transcriber) = pipeline_deps();
            manager
                .start_with(
                    None,
                    SessionMode::Dictation,
                    None,
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        /// The pipeline processes accepted audio asynchronously, so the
        /// live append lands a few ticks after the send.
        async fn wait_for_segment_count(storage: &StorageManager, expected: i64) {
            for _ in 0..100 {
                let meetings = storage.list_meetings().unwrap();
                if meetings.first().is_some_and(|m| m.segment_count >= expected) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("segments did not reach the database in time");
        }

        /// A successful start owns exactly one open meeting row before any
        /// audio flows (FR-1), so the MCP server can find it immediately.
        #[tokio::test]
        async fn start_creates_active_row_before_recording() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(meetings.len(), 1);
            assert_eq!(meetings[0].mode, "meeting");
            assert_eq!(meetings[0].ended_at, None);
            assert_eq!(meetings[0].segment_count, 0);
        }

        /// Starts a Meeting through the shared core with an injected title
        /// lookup, exercising the captured-subject path without touching the
        /// global monitor that parallel tests share.
        async fn start_meeting_with_title(manager: &SessionManager, subject: &str) {
            let (vad_factory, transcriber) = pipeline_deps();
            let subject = subject.to_string();
            manager
                .start_session_with(
                    None,
                    SessionMode::Meeting,
                    Some(FAKE_PID),
                    None,
                    vad_factory,
                    transcriber,
                    None,
                    None,
                    None,
                    None,
                    move |_| Some(subject),
                )
                .await
                .unwrap();
        }

        /// A Meeting records the subject its target app exposes as its title,
        /// captured once at creation from the monitor lookup.
        #[tokio::test]
        async fn meeting_persists_the_captured_subject_as_its_title() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting_with_title(&manager, "standup").await;
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(meetings.len(), 1);
            assert_eq!(meetings[0].title, "standup");
        }

        /// Without a captured subject the shared core still names the row
        /// with the timestamp title, matching the stored `started_at`.
        #[tokio::test]
        async fn meeting_without_subject_uses_the_timestamp_title() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(meetings.len(), 1);
            assert_eq!(
                meetings[0].title,
                super::super::timestamp_title(meetings[0].started_at)
            );
        }

        /// Attribution wait (task 2.3): a faster-than-realtime import uses the
        /// long offline budget so the collector never writes a row before the
        /// engine answers, while live sessions keep the interactive budget.
        #[test]
        fn import_waits_longer_than_live_for_a_line_label() {
            assert_eq!(super::super::line_wait_for(true), super::super::IMPORT_LINE_WAIT);
            assert_eq!(super::super::line_wait_for(false), super::super::LINE_TIMEOUT);
            assert!(super::super::IMPORT_LINE_WAIT > super::super::LINE_TIMEOUT);
        }

        /// Import wiring (task 1.3): the file-fed path starts no live capture,
        /// records under the `import` mode, and persists sessions fed on its
        /// far-side (loopback) track exactly like a Meeting.
        #[tokio::test]
        async fn start_import_feeds_a_file_track_without_capture() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, transcriber) = pipeline_deps();
            let (loopback, _pacer) = manager
                .start_import_with(None, vad_factory, transcriber, None, None, None)
                .await
                .unwrap();

            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(manager.mode(), Some(SessionMode::Import));
            // No live capture track: the decoded file owns the far side.
            assert_eq!(engine.process_starts.load(Ordering::SeqCst), 0);
            assert_eq!(engine.mic_starts.load(Ordering::SeqCst), 0);
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(meetings.len(), 1);
            assert_eq!(meetings[0].mode, "import");

            // 31 s of decoded audio on the far side: two 12 s force cuts while
            // recording, plus the stop-time flush of the trailing 7 s.
            for s in 0..31u64 {
                loopback
                    .send(AudioChunk {
                        capture_start_ms: s * 1000,
                        pcm_data: vec![0.0; 16_000],
                        sample_rate: 16_000,
                        channels: 1,
                    })
                    .await
                    .unwrap();
            }
            drop(loopback);
            wait_for_segment_count(&manager.storage, 1).await;

            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
        }

        /// Single-session rule (task 5.2): an import started while a live
        /// session is active is refused, and the live session keeps running
        /// untouched (same meeting row, still recording).
        #[tokio::test]
        async fn an_import_is_refused_while_a_live_session_runs() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            let meeting_id = manager.storage.list_meetings().unwrap()[0].id;

            let (vad_factory, transcriber) = pipeline_deps();
            let err = manager
                .start_import_with(None, vad_factory, transcriber, None, None, None)
                .await
                .err()
                .expect("an import must be refused while a session is live");
            assert!(err.to_string().contains("already running"), "{err:#}");

            // The live session is unaffected: still recording the same row,
            // and no orphan import meeting was created.
            assert_eq!(manager.state(), SessionState::Recording);
            assert_eq!(manager.mode(), Some(SessionMode::Meeting));
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(meetings.len(), 1);
            assert_eq!(meetings[0].id, meeting_id);
            assert_eq!(meetings[0].ended_at, None);
            assert_eq!(meetings[0].mode, "meeting");
        }

        /// Live persistence (FR-2) plus stop completion: an accepted final
        /// segment reaches the database while the session is still
        /// recording, and stop completes the existing row instead of
        /// inserting a duplicate meeting or segment. Each force cut has an
        /// unknown speaker and therefore remains a separate transcript row.
        #[tokio::test]
        async fn segments_persist_live_and_stop_completes_the_row() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_dictation(&manager).await;
            let meeting_id = manager.storage.list_meetings().unwrap()[0].id;

            // 31 s of speech: two 12 s force-cut segments while recording
            // (MAX_SEGMENT_MS), plus the stop-time flush of the trailing 7 s;
            // each has the unknown speaker ID.
            engine.send_speech_seconds(31);
            wait_for_segment_count(&manager.storage, 1).await;
            let active = manager.storage.list_meetings().unwrap();
            assert_eq!(active.len(), 1);
            assert_eq!(
                active[0].ended_at, None,
                "live appends keep the row in progress"
            );

            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(
                meetings.len(),
                1,
                "stop must complete, never duplicate, the row"
            );
            assert!(meetings[0].ended_at.is_some());
            assert_eq!(meetings[0].segment_count, 3);
            let detail = manager.storage.get_meeting(meeting_id).unwrap().unwrap();
            assert_eq!(detail.segments.len(), 3);
            assert!(detail.segments.iter().all(|s| s.text == "fake transcript"));
            // Wall-clock rebasing (P1): capture-relative zero becomes the
            // session's started_at.
            assert!(detail.segments[0].start_ms >= meetings[0].started_at);
        }

        /// Write-failure behavior (design §Failure Policy): a failed live
        /// append waits in the retry buffer, stop reports a retryable error
        /// with the row still in progress, and a repaired retry appends the
        /// buffered segments and completes the row exactly once.
        #[tokio::test]
        async fn failed_appends_stay_active_until_stop_retry_succeeds() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_dictation(&manager).await;
            let meeting_id = manager.storage.list_meetings().unwrap()[0].id;

            // Break the foreign key by moving the row aside: live appends
            // fail and the accepted segments must wait in the retry buffer.
            {
                let conn = manager.storage.conn();
                conn.execute(
                    "UPDATE meetings SET id = 999999 WHERE id = ?1",
                    [meeting_id],
                )
                .unwrap();
            }
            engine.send_speech_seconds(31);
            assert!(
                manager.stop_with().await.is_err(),
                "an unpersistable segment must fail the stop"
            );
            assert_eq!(manager.state(), SessionState::Finalizing);

            // Repair the row: it is still in progress (never completed with
            // unpersisted segments), and the retry succeeds.
            {
                let conn = manager.storage.conn();
                conn.execute(
                    "UPDATE meetings SET id = ?1 WHERE id = 999999",
                    [meeting_id],
                )
                .unwrap();
                let ended: Option<i64> = conn
                    .query_row(
                        "SELECT ended_at FROM meetings WHERE id = ?1",
                        [meeting_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    ended, None,
                    "a failed stop must leave the meeting in progress"
                );
            }
            manager.stop_with().await.unwrap();
            assert_eq!(manager.state(), SessionState::Done);
            let meetings = manager.storage.list_meetings().unwrap();
            assert_eq!(meetings.len(), 1);
            assert!(meetings[0].ended_at.is_some());
            assert_eq!(meetings[0].segment_count, 3);
        }

        /// Cancel tombstones the active row; everything already persisted
        /// for it stays behind for sync (task 4.1).
        #[tokio::test]
        async fn cancel_tombstones_the_active_row() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_dictation(&manager).await;
            let id = manager.storage.list_meetings().unwrap()[0].id;

            engine.send_speech_seconds(31);
            manager.cancel_with().await;
            let deleted: bool = manager
                .storage
                .conn()
                .query_row(
                    "SELECT deleted_at IS NOT NULL FROM meetings WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(deleted, "cancel must tombstone the active row");
        }

        // ---- App exit while a session is live (tray Quit) ----

        /// Quit mid-recording: exit finalizes like a user stop, so the open
        /// tail lands, the row gets `ended_at` and the slot ends Done. The
        /// trailing 7 s exist only in the open segment and were lost when
        /// exit skipped the stop.
        #[tokio::test]
        async fn exit_finalizes_a_recording_session() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_dictation(&manager).await;
            let meeting_id = manager.storage.list_meetings().unwrap()[0].id;
            engine.send_speech_seconds(31);
            wait_for_segment_count(&manager.storage, 1).await;

            manager.finalize_for_exit_with().await.unwrap();

            assert_eq!(manager.state(), SessionState::Done);
            let meetings = manager.storage.list_meetings().unwrap();
            assert!(meetings[0].ended_at.is_some(), "exit must write ended_at");
            let detail = manager.storage.get_meeting(meeting_id).unwrap().unwrap();
            assert_eq!(detail.segments.len(), 3);
            assert!(detail.segments.iter().all(|s| s.text == "fake transcript"));
        }

        /// A paused session still holds an open row: exit completes it too.
        #[tokio::test]
        async fn exit_finalizes_a_paused_session() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            start_meeting(&manager).await;
            manager.pause_with().await.unwrap();

            manager.finalize_for_exit_with().await.unwrap();

            assert_eq!(manager.state(), SessionState::Done);
            let meetings = manager.storage.list_meetings().unwrap();
            assert!(meetings[0].ended_at.is_some(), "exit must write ended_at");
        }

        /// Stop, then Quit while the drain still runs: exit must wait for
        /// that stop. A second stop would take the retry path and complete
        /// the row before the slow segments landed.
        #[tokio::test]
        async fn exit_waits_for_a_stop_that_is_already_draining() {
            let engine = FakeEngine::new();
            let (manager, _dir) = manager_with(&engine);
            let (vad_factory, _) = pipeline_deps();
            let slow_asr: SegmentTranscriber = Arc::new(|_: Vec<f32>| {
                std::thread::sleep(Duration::from_millis(300));
                Ok("fake transcript".to_string())
            });
            manager
                .start_with(
                    None,
                    SessionMode::Dictation,
                    None,
                    None,
                    vad_factory,
                    slow_asr,
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            let meeting_id = manager.storage.list_meetings().unwrap()[0].id;
            engine.send_speech_seconds(31);

            let manager = Arc::new(manager);
            let stop = tokio::spawn({
                let manager = Arc::clone(&manager);
                async move { manager.stop_with().await }
            });
            for _ in 0..100 {
                if manager.state() == SessionState::Finalizing {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(manager.state(), SessionState::Finalizing);

            manager.finalize_for_exit_with().await.unwrap();

            // Returned only after the in-flight stop drained every segment.
            assert_eq!(manager.state(), SessionState::Done);
            let detail = manager.storage.get_meeting(meeting_id).unwrap().unwrap();
            assert_eq!(detail.segments.len(), 3);
            assert!(detail.segments.iter().all(|s| s.text == "fake transcript"));
            stop.await.unwrap().unwrap();
        }

        /// The exit wait is capped even when the drain blocks its thread the
        /// way the streaming finalize does (a synchronous reply wait inside
        /// the async stop), so a stuck finalize cannot keep the app alive.
        #[tokio::test]
        async fn exit_wait_is_capped_even_when_the_drain_blocks_its_thread() {
            let started = Instant::now();
            let finished = finish_within(Duration::from_millis(100), async {
                std::thread::sleep(Duration::from_secs(3));
            })
            .await;
            assert!(!finished, "a stuck drain must time out");
            assert!(started.elapsed() < Duration::from_secs(2));
            assert!(finish_within(Duration::from_secs(5), async {}).await);
        }
    }

    mod sink_tests {
        use super::super::{SegmentSink, SessionMode, SessionSegment};
        use crate::audio_toolkit::audio::{TranscriptSegment, TrackId};

        fn seg(text: &str) -> TranscriptSegment {
            TranscriptSegment {
                session_id: 1,
                track_id: TrackId::Mic,
                start_ms: 0,
                end_ms: 1000,
                text: text.to_string(),
                is_final: true,
                chapter_boundary: false,
            }
        }

        /// Chapter-boundary marker as emitted by the pipeline: empty text,
        /// not final, `chapter_boundary` set.
        fn marker() -> TranscriptSegment {
            TranscriptSegment {
                session_id: 1,
                track_id: TrackId::Loopback,
                start_ms: 1000,
                end_ms: 1000,
                text: String::new(),
                is_final: false,
                chapter_boundary: true,
            }
        }

        #[test]
        fn lecture_first_speech_is_chapter_one() {
            let mut sink = SegmentSink::new(SessionMode::Lecture);
            let out: SessionSegment = sink.accept(seg("hello")).unwrap();
            assert_eq!(out.chapter_title.as_deref(), Some("第 1 章"));
        }

        #[test]
        fn lecture_marker_starts_new_chapter() {
            let mut sink = SegmentSink::new(SessionMode::Lecture);
            let _ = sink.accept(seg("hello")).unwrap(); // 第 1 章
            // The marker itself is consumed, never stored.
            assert!(sink.accept(marker()).is_none());
            let out = sink.accept(seg("again")).unwrap();
            assert_eq!(out.chapter_title.as_deref(), Some("第 2 章"));
        }

        #[test]
        fn lecture_leading_silence_is_ignored() {
            let mut sink = SegmentSink::new(SessionMode::Lecture);
            assert!(sink.accept(marker()).is_none());
            let out = sink.accept(seg("first words")).unwrap();
            assert_eq!(out.chapter_title.as_deref(), Some("第 1 章"));
        }

        #[test]
        fn plain_modes_drop_markers_and_skip_titles() {
            let mut meeting = SegmentSink::new(SessionMode::Meeting);
            assert!(meeting.accept(marker()).is_none());
            let out = meeting.accept(seg("talk")).unwrap();
            assert_eq!(out.chapter_title, None);

            let mut dictation = SegmentSink::new(SessionMode::Dictation);
            assert!(dictation.accept(marker()).is_none());
        }
    }

    mod merge_tests {
        use super::super::{MergeState, SessionSegment};
        use crate::audio_toolkit::audio::TrackId;
        use crate::listen::storage::SegmentInput;

        const UNKNOWN: i64 = 7;

        fn state() -> MergeState {
            MergeState {
                row_id: 1,
                track_id: TrackId::Loopback,
                speaker_id: 3,
                row_speaker_id: Some(3),
                cluster_key: None,
                chapter_title: None,
                start_ms: 0,
                end_ms: 10_000,
                row_start_ms: 0,
                row_end_ms: 10_000,
                text: "first".into(),
            }
        }

        fn continuation(track: TrackId, start_ms: u64) -> (SessionSegment, SegmentInput) {
            (
                SessionSegment {
                    track_id: track,
                    start_ms,
                    end_ms: start_ms + 4000,
                    text: "next".into(),
                    chapter_title: None,
                },
                SegmentInput {
                    speaker_id: Some(3),
                    start_ms: 0,
                    end_ms: 0,
                    text: "next".into(),
                    chapter_title: None,
                    is_overlapping: false,
                },
            )
        }

        fn accepts(state: &MergeState, pair: &(SessionSegment, SegmentInput)) -> bool {
            let (seg, input) = pair;
            state.accepts(seg, input, UNKNOWN, None)
        }

        #[test]
        fn same_speaker_small_gap_merges() {
            // 450 ms endpoint cut inside one speaker's turn.
            assert!(accepts(&state(), &continuation(TrackId::Loopback, 10_450)));
            // 12 s forced cut continues with ~zero gap.
            assert!(accepts(&state(), &continuation(TrackId::Loopback, 10_000)));
            assert!(accepts(&state(), &continuation(TrackId::Loopback, 12_000)));
        }

        #[test]
        fn speaker_change_breaks_merge() {
            let (seg, mut input) = continuation(TrackId::Loopback, 10_450);
            input.speaker_id = Some(4);
            assert!(!state().accepts(&seg, &input, UNKNOWN, None));
        }

        #[test]
        fn consecutive_unknown_rows_stay_separate() {
            let previous = MergeState { speaker_id: UNKNOWN, ..state() };
            let (seg, mut input) = continuation(TrackId::Loopback, 10_000);
            for id in [None, Some(UNKNOWN)] {
                input.speaker_id = id;
                assert!(!previous.accepts(&seg, &input, UNKNOWN, None));
            }
        }

        #[test]
        fn long_pause_breaks_merge() {
            assert!(!accepts(
                &state(),
                &continuation(TrackId::Loopback, 12_001)
            ));
        }

        #[test]
        fn out_of_order_and_track_change_break_merge() {
            assert!(!accepts(&state(), &continuation(TrackId::Loopback, 9_999)));
            assert!(!accepts(&state(), &continuation(TrackId::Mic, 10_450)));
        }

        #[test]
        fn chapter_change_breaks_merge() {
            // Lecture chapters never merge across the boundary.
            let (seg, mut input) = continuation(TrackId::Loopback, 10_450);
            input.chapter_title = Some("第 2 章".into());
            assert!(!state().accepts(&seg, &input, UNKNOWN, None));
        }

        #[test]
        fn full_row_stops_merging() {
            let mut full = state();
            full.text = "字".repeat(196);
            // 196 + "next" (4) still fits the 200-char cap.
            assert!(accepts(&full, &continuation(TrackId::Loopback, 10_450)));
            full.text.push('字');
            assert!(!accepts(&full, &continuation(TrackId::Loopback, 10_450)));
        }

        #[test]
        fn merged_text_joins_by_script() {
            use crate::managers::transcription::join_segment_texts;
            assert_eq!(
                join_segment_texts(&["我们开会。".into(), "然后".into()]),
                "我们开会。然后"
            );
            assert_eq!(
                join_segment_texts(&["first".into(), "next".into()]),
                "first next"
            );
        }
    }
}
