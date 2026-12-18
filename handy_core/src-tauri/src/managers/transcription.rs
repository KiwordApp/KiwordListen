use crate::audio_toolkit::audio::{
    ExternalAudioFrame, ExternalAudioSession, SegmentTranscriber, SessionEvent, SessionOptions,
    TrackId, TranscribeError, VadFactory,
};
use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
use crate::listen::caption_lines::{FinalLine, LineAssembler};
use crate::audio_toolkit::{
    apply_custom_words, detect_output_language, normalize_transcription_output,
    remove_filler_words, OutputLanguageEvidence,
};
use crate::managers::audio::{create_vad_detector, AudioRecordingManager};
use crate::managers::model::{EngineType, ModelManager};
use crate::settings::{
    get_settings, AppSettings, ModelUnloadTimeout, OrtAcceleratorSetting,
    TranscribeAcceleratorSetting,
};
use anyhow::Result;
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Emitter, Manager};
use tauri_specta::Event;
use tokio::sync::mpsc as async_mpsc;
use transcribe_cpp::{
    Backend, Feature, Model, ModelOptions, RunExtension, RunOptions, Session, StreamOptions, Task,
    WhisperRunOptions,
};
use transcribe_rs::{
    onnx::{
        canary::CanaryModel,
        cohere::CohereModel,
        gigaam::GigaAMModel,
        moonshine::{MoonshineModel, MoonshineVariant, StreamingModel},
        parakeet::{ParakeetModel, ParakeetParams, TimestampGranularity},
        sense_voice::{SenseVoiceModel, SenseVoiceParams},
        Quantization,
    },
    SpeechModel, TranscribeOptions,
};

const STREAM_PERF_LOG_INTERVAL: Duration = Duration::from_secs(5);
/// A single `stream.feed` slower than this gets its own diagnostics line.
const STREAM_SLOW_FEED_THRESHOLD: Duration = Duration::from_millis(300);
const STREAM_FINALIZE_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// No audio fed to the worker for this long means the capture tracks went
/// quiet (e.g. an invalidated audio device): neither track delivers chunks
/// any more — silence alone still produces zero-sample chunks. The worker
/// keeps the stream open and tells the UI (`StreamStallEvent`): capture can
/// recover on its own (loopback retarget, mic reopen) and nothing restarts a
/// stream that has ended.
const STREAM_FEED_STARVATION_TIMEOUT: Duration = Duration::from_secs(5);
/// Trailing silence that closes one segmented-dictation segment. Kept in
/// step with Listen's ENDPOINT_SILENCE_MS so the standalone dictation path and the
/// full Listen session share the same caption latency profile.
const DICTATION_ENDPOINT_SILENCE_MS: u64 = 450;
/// Hard cap on a single segmented-dictation segment. Mirrors Listen's
/// MAX_SEGMENT_MS (see session.rs) — 12 s rather than 30 s so monologue
/// dictation sessions see the same first-word latency improvements).
const DICTATION_MAX_SEGMENT_MS: u64 = 12_000;
/// Pending finals allowed before segmentation stalls behind the transcriber
/// (mirrors the pipeline's segment channel sizing).
const DICTATION_EVENT_CAPACITY: usize = 256;

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Synchronization skeleton of [`TranscriptionManager::ensure_model_loaded`],
/// factored out so the flag/condvar choreography is unit-testable without an
/// app handle. Blocks while another load is in flight, returns immediately if
/// a model is loaded and no reload is pending, otherwise runs one synchronous
/// load attempt; its result (or a still-unusable model after that attempt) is
/// surfaced to the caller.
fn ensure_model_loaded_with(
    is_loading: &Arc<Mutex<bool>>,
    loading_condvar: &Arc<Condvar>,
    reload_model_on_next_use: &AtomicBool,
    is_model_loaded: impl Fn() -> bool,
    attempt_load: impl Fn() -> Result<()>,
) -> Result<()> {
    let mut attempted_once = false;
    loop {
        // Wait out any in-flight load so we never race it.
        let mut loading = is_loading.lock().unwrap();
        while *loading {
            loading = loading_condvar.wait(loading).unwrap();
        }

        let reload_pending = reload_model_on_next_use.load(Ordering::Acquire);
        if is_model_loaded() && !reload_pending {
            // Fast path: a usable model is already in place.
            return Ok(());
        }
        if attempted_once {
            // Our single synchronous attempt did not leave a usable model
            // behind — report failure instead of retrying forever.
            anyhow::bail!("no transcription model available");
        }

        // Claim the loading flag for this synchronous attempt. The manual
        // clear-and-notify below mirrors `LoadingGuard`'s contract without
        // RAII, because a guard would drop before the re-lock below.
        *loading = true;
        drop(loading);
        if reload_pending {
            reload_model_on_next_use.store(false, Ordering::Release);
        }
        let result = attempt_load();
        let mut loading = is_loading.lock().unwrap();
        *loading = false;
        loading_condvar.notify_all();
        result?;
        attempted_once = true;
    }
}

/// Two-pass EngineType-aware fallback selection over the model list: prefer a
/// downloaded model sharing the given engine type, then accept any downloaded
/// model. Pure so the scan order is unit-testable.
fn select_fallback_model(
    models: &[crate::managers::model::ModelInfo],
    engine_type: Option<EngineType>,
) -> Option<String> {
    if let Some(engine_type) = engine_type {
        if let Some(same_engine) = models
            .iter()
            .find(|m| m.is_downloaded && m.engine_type == engine_type)
        {
            return Some(same_engine.id.clone());
        }
    }
    models
        .iter()
        .find(|m| m.is_downloaded)
        .map(|m| m.id.clone())
}

#[derive(Clone, Debug, Serialize)]
pub struct ModelStateEvent {
    pub event_type: String,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub error: Option<String>,
}

/// Live transcription snapshot emitted to the overlay during a streaming run.
/// `committed` is the append-only, flicker-free prefix; `tentative` is the
/// volatile suffix the model may still rewrite.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct StreamTextEvent {
    pub committed: String,
    pub tentative: String,
}

/// Per-line caption event pushed to UIs during a streaming transcription run.
/// UIs can build a proper "逐句字幕" view by tracking `line_id`:
///
/// * `is_final == false` → live-updating caption line for `line_id`
///   (rewrite `text` in place for the same id).
/// * `is_final == true`  → the line is now stable. Commit it to the transcript
///   and drop the tentative `line_id` entry so it no longer re-renders.
///
/// `start_ms` is the absolute wall-clock time (epoch ms) of the line, so the
/// meeting UI renders a real clock time rather than an offset from start.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct StreamCaptionEvent {
    /// Stable identifier for the currently live line (see type docs above).
    pub line_id: u64,
    /// Speaker label, or empty string if attribution is not available.
    pub speaker: String,
    /// Caption text for this line. Overwrites in place on the same `line_id`.
    pub text: String,
    /// Absolute wall-clock epoch ms of this line. UIs format it as a local
    /// clock time.
    pub start_ms: u64,
    /// When true this line is stable; when false it is the currently live
    /// rewriting line.
    pub is_final: bool,
}

/// Phase of the streaming overlay card, emitted to drive its UI state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum StreamPhase {
    /// Receiving audio / live text (or waiting for the stream to begin). Rust
    /// does not emit this today; the frontend starts in this phase and Rust only
    /// emits transitions away from it.
    Listening,
    /// Finalizing or post-processing — show a spinner.
    Working,
}

/// Semantic kind of "working" phase, used to localize the spinner label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum StreamWorkKind {
    Transcribing,
    Polishing,
}

/// Emitted to switch the streaming overlay to a working spinner.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct StreamPhaseEvent {
    pub phase: StreamPhase,
    /// Present only when `phase` is `Working`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<StreamWorkKind>,
}

/// Emitted while the live stream's audio feed is quiet. `true` means no audio
/// has reached the stream worker for a while; it repeats on every further
/// timeout so a webview that mounts mid-stall catches up. `false` follows once
/// audio flows again or the stream ends.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct StreamStallEvent {
    pub stalled: bool,
}

/// Tracks whether the stream worker's audio feed has gone quiet, so a stall is
/// logged once per episode instead of on every timeout.
struct FeedWatch {
    last_audio: Instant,
    stalled: bool,
}

impl FeedWatch {
    fn new() -> Self {
        Self {
            last_audio: Instant::now(),
            stalled: false,
        }
    }

    /// A starvation timeout elapsed with no audio. True only for the first
    /// timeout of a stall.
    fn timed_out(&mut self) -> bool {
        !std::mem::replace(&mut self.stalled, true)
    }

    /// Audio arrived. Returns how long the feed was quiet when this ends a
    /// stall, `None` when there was no stall to end.
    fn fed(&mut self) -> Option<Duration> {
        let quiet = self.last_audio.elapsed();
        self.last_audio = Instant::now();
        std::mem::replace(&mut self.stalled, false).then_some(quiet)
    }

    fn is_stalled(&self) -> bool {
        self.stalled
    }
}

/// Commands sent to the streaming worker thread. Audio frames and the finalize
/// request travel the same channel so FIFO ordering guarantees every fed frame
/// is processed before finalize runs.
enum StreamCmd {
    Feed(Vec<f32>),
    /// Flush the stream and reply with the final text, or `None` if no stream
    /// was ever active (caller should fall back to batch transcription).
    Finalize(mpsc::Sender<Option<FinalizedStreamText>>),
    Cancel,
}

struct FinalizedStreamText {
    text: String,
    output_language: OutputLanguageEvidence,
    /// The streaming model's supported languages, for text-based detection.
    supported_languages: Vec<String>,
}

/// One committed streaming line delivered to a Rust-side consumer (the Listen
/// session pipeline), so it can persist exactly the text the overlay already
/// shows instead of transcribing the same audio a second time.
#[derive(Clone, Debug)]
pub struct StreamCommittedLine {
    /// Session-relative start of this line (ms): the stream position where
    /// its first text appeared.
    pub start_ms: u64,
    /// Session-relative end of this line (ms): the stream position of its
    /// last text; always `>= start_ms`.
    pub audio_ms: u64,
    /// Final text of this line (trimmed, never empty).
    pub text: String,
}

/// Routes real-time audio frames to the active streaming worker. Shared between
/// the [`TranscriptionManager`] (opens/closes the route) and the audio recorder's
/// per-frame callback (feeds frames). The recorder holds an `Arc<StreamRouter>`
/// directly, so a frame with no stream pending costs a single relaxed atomic
/// load — no Tauri state lookup, no mutex lock.
pub struct StreamRouter {
    /// Command channel to the active streaming worker, present from
    /// `start_stream` until `finalize_stream`/`cancel_stream`.
    tx: Mutex<Option<mpsc::Sender<StreamCmd>>>,
    /// True while a stream is pending or active (channel is open). The audio
    /// callback checks this first to avoid the mutex lock when no stream runs.
    open: Arc<AtomicBool>,
    /// Optional Rust-side consumer for committed lines. Present only when the
    /// caller started the stream through `start_stream_with_lines` (the Listen
    /// session path); `None` on the plain dictation path, where the overlay
    /// events are the only consumer.
    lines: Mutex<Option<async_mpsc::UnboundedSender<StreamCommittedLine>>>,
    /// Samples sent to the worker since `open` (diagnostics: minus the
    /// samples the worker has fed, this is the channel's queue depth).
    sent_samples: AtomicU64,
}

impl StreamRouter {
    fn new() -> Self {
        Self {
            tx: Mutex::new(None),
            open: Arc::new(AtomicBool::new(false)),
            lines: Mutex::new(None),
            sent_samples: AtomicU64::new(0),
        }
    }

    /// Open a fresh command channel for a new streaming session, returning the
    /// receiver the worker should drain. Caller must ensure no prior channel is
    /// still open.
    fn open(&self) -> mpsc::Receiver<StreamCmd> {
        let (tx, rx) = mpsc::channel::<StreamCmd>();
        *self.tx.lock().unwrap() = Some(tx);
        self.sent_samples.store(0, Ordering::Relaxed);
        self.open.store(true, Ordering::Relaxed);
        rx
    }

    /// Take the sender out (closing the channel to new feeds). Returns the
    /// sender so the caller can send the final `Finalize`/`Cancel` command.
    fn take(&self) -> Option<mpsc::Sender<StreamCmd>> {
        self.open.store(false, Ordering::Relaxed);
        self.tx.lock().unwrap().take()
    }

    /// Drop the channel and mark closed without sending a final command (used
    /// when the worker exits without a finalize/cancel handshake).
    fn clear(&self) {
        self.open.store(false, Ordering::Relaxed);
        *self.tx.lock().unwrap() = None;
    }

    /// Forward a 16 kHz frame to the active streaming worker. Cheap no-op (a
    /// single relaxed atomic load) when no stream is pending.
    pub fn feed(&self, frame: &[f32]) {
        if !self.open.load(Ordering::Relaxed) {
            return;
        }
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            self.sent_samples
                .fetch_add(frame.len() as u64, Ordering::Relaxed);
            let _ = tx.send(StreamCmd::Feed(frame.to_vec()));
        }
    }

    /// Whether a stream is pending or active.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    /// Attach (or clear) the Rust-side committed-line consumer for the next
    /// stream. Always called by `start_stream_inner` before the worker starts,
    /// so a plain `start_stream` clears any sink left by a previous session.
    fn set_lines_sink(&self, tx: Option<async_mpsc::UnboundedSender<StreamCommittedLine>>) {
        *self.lines.lock().unwrap() = tx;
    }

    /// Close the committed-line channel: the consumer's `recv` returns `None`
    /// once every already-delivered line has been drained. Called when the
    /// stream worker exits so the Listen bridge task can flush its last line.
    fn clear_lines_sink(&self) {
        *self.lines.lock().unwrap() = None;
    }

    /// Deliver one committed line to the Rust-side consumer, if any. Only ever
    /// called by the stream worker; a cheap no-op on the plain dictation path.
    fn emit_line(&self, line: StreamCommittedLine) {
        if let Some(tx) = self.lines.lock().unwrap().as_ref() {
            let _ = tx.send(line);
        }
    }
}

/// Internal state of one active segmented dictation session held by the
/// [`DictationRouter`]. The session is an `Option` so `take` can move it out
/// for async finalization without leaving a dangling route behind.
struct DictationRoute {
    session_id: u64,
    input_tx: async_mpsc::Sender<ExternalAudioFrame>,
    session: Option<ExternalAudioSession>,
    events: async_mpsc::Receiver<SessionEvent>,
    /// Samples fed so far at the 16 kHz working rate; drives the
    /// capture-timeline timestamps the pipeline expects.
    total_samples: u64,
}

/// Routes recorder audio frames into an active VAD-segmented dictation
/// session — the batch-path counterpart of [`StreamRouter`]. Shared between
/// the [`TranscriptionManager`] (opens/closes the route) and the audio
/// recorder's per-frame callback, so a frame with no session pending costs a
/// single relaxed atomic load.
pub struct DictationRouter {
    route: Mutex<Option<DictationRoute>>,
    /// True while a segmented dictation session is open. The audio callback
    /// checks this first to avoid the mutex lock when the batch path runs.
    open: Arc<AtomicBool>,
}

impl DictationRouter {
    fn new() -> Self {
        Self {
            route: Mutex::new(None),
            open: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Publish a freshly started session and begin routing frames into it.
    fn open(&self, session: ExternalAudioSession, events: async_mpsc::Receiver<SessionEvent>) {
        let mut guard = self.route.lock().unwrap();
        // A stale route (a previous start failed before its matching cancel)
        // is dropped here, which also closes its pipeline.
        *guard = Some(DictationRoute {
            session_id: session.session_id(),
            input_tx: session.input_sender(),
            session: Some(session),
            events,
            total_samples: 0,
        });
        self.open.store(true, Ordering::Relaxed);
    }

    /// Close the route and hand back the session plus its event stream for
    /// async finalization. `None` when no segmented session is active.
    fn take(&self) -> Option<(ExternalAudioSession, async_mpsc::Receiver<SessionEvent>)> {
        self.open.store(false, Ordering::Relaxed);
        let mut guard = self.route.lock().unwrap();
        guard.take().and_then(|mut route| {
            let events = route.events;
            route.session.take().map(|session| (session, events))
        })
    }

    /// Drop an active segmented session without producing text (cancel paths
    /// and failed starts). Dropping the route closes the pipeline's input and
    /// its event receiver, which shuts the background tasks down.
    fn cancel(&self) {
        self.open.store(false, Ordering::Relaxed);
        *self.route.lock().unwrap() = None;
    }

    /// Forward one 16 kHz mono frame to the active segmented dictation
    /// session. Cheap no-op (a single relaxed atomic load) when no session is
    /// open. Runs on the recorder's consumer thread: the blocking send applies
    /// backpressure to capture instead of dropping audio.
    pub fn feed(&self, frame: &[f32]) {
        if !self.open.load(Ordering::Relaxed) {
            return;
        }
        let mut guard = self.route.lock().unwrap();
        let Some(route) = guard.as_mut() else {
            return;
        };
        // Capture-timeline timestamps accumulate from the session's first
        // frame; the pipeline only uses them for relative segment bounds.
        let start_ms = route.total_samples * 1000 / u64::from(WHISPER_SAMPLE_RATE);
        route.total_samples += frame.len() as u64;
        let _ = route.input_tx.blocking_send(ExternalAudioFrame {
            session_id: route.session_id,
            track_id: TrackId::Mic,
            capture_start_ms: start_ms,
            sample_rate: WHISPER_SAMPLE_RATE,
            channels: 1,
            pcm: frame.to_vec(),
        });
    }
}

/// Join segmented dictation texts into one output. A space is inserted only
/// between word-script characters (Latin and friends); CJK scripts
/// concatenate directly, matching how the model would have emitted the text
/// in a single pass.
pub(crate) fn join_segment_texts(segments: &[String]) -> String {
    let mut joined = String::new();
    for segment in segments {
        if joined.is_empty() {
            joined.push_str(segment);
            continue;
        }
        let needs_space = joined
            .chars()
            .next_back()
            .is_some_and(|c: char| c.is_ascii_alphanumeric())
            && segment
                .chars()
                .next()
                .is_some_and(|c: char| c.is_ascii_alphanumeric());
        if needs_space {
            joined.push(' ');
        }
        joined.push_str(segment);
    }
    joined
}

enum LoadedEngine {
    /// Whisper-family models (whisper, breeze-asr, custom .bin/.gguf) via
    /// transcribe-cpp. Holds the live `Session`, which keeps its `Model` alive
    /// internally, so repeated dictation reuses the session without reloading.
    TranscribeCpp(Session),
    Parakeet(ParakeetModel),
    Moonshine(MoonshineModel),
    MoonshineStreaming(StreamingModel),
    SenseVoice(SenseVoiceModel),
    GigaAM(GigaAMModel),
    Canary(CanaryModel),
    Cohere(CohereModel),
}

/// RAII guard that clears the `is_loading` flag and notifies waiters on drop.
/// Ensures the loading flag is always reset, even on early returns or panics.
pub struct LoadingGuard {
    is_loading: Arc<Mutex<bool>>,
    loading_condvar: Arc<Condvar>,
}

impl Drop for LoadingGuard {
    fn drop(&mut self) {
        // Recover from a poisoned mutex instead of panicking —
        // a panic inside Drop calls abort().
        let mut is_loading = match self.is_loading.lock() {
            Ok(g) => g,
            Err(e) => {
                warn!("Recovered poisoned is_loading mutex during LoadingGuard drop — a panic occurred earlier this session");
                e.into_inner()
            }
        };
        *is_loading = false;
        self.loading_condvar.notify_all();
    }
}

/// RAII guard that clears the streaming worker/lease flags on any worker exit -
/// normal return, early return, or a panic in an engine call that unwinds the
/// detached worker thread. Tokens prevent an older worker from clearing a newer
/// worker's state if a start/finalize race ever slips through.
struct StreamWorkerGuard {
    worker_id: u64,
    active_stream_worker: Arc<AtomicU64>,
    active_engine_lease: Arc<AtomicU64>,
    stream_active: Arc<AtomicBool>,
    /// Used to close the committed-line channel when the worker exits, so a
    /// Rust-side consumer (the Listen bridge) sees the stream end.
    router: Arc<StreamRouter>,
}

impl Drop for StreamWorkerGuard {
    fn drop(&mut self) {
        if self.active_stream_worker.load(Ordering::Acquire) == self.worker_id {
            self.stream_active.store(false, Ordering::Release);
        }
        let _ = self.active_engine_lease.compare_exchange(
            self.worker_id,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        let _ = self.active_stream_worker.compare_exchange(
            self.worker_id,
            0,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        // End the committed-line channel last: the finalize reply has already
        // been sent by now, so a consumer awaiting the last line wakes up.
        self.router.clear_lines_sink();
    }
}

#[derive(Clone)]
pub struct TranscriptionManager {
    engine: Arc<Mutex<Option<LoadedEngine>>>,
    model_manager: Arc<ModelManager>,
    app_handle: AppHandle,
    current_model_id: Arc<Mutex<Option<String>>>,
    last_activity: Arc<AtomicU64>,
    shutdown_signal: Arc<AtomicBool>,
    watcher_handle: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
    is_loading: Arc<Mutex<bool>>,
    loading_condvar: Arc<Condvar>,
    reload_model_on_next_use: Arc<AtomicBool>,
    /// Routes real-time audio frames to the active streaming worker; see
    /// [`StreamRouter`]. Shared with the audio recorder so per-frame feeds skip
    /// Tauri state and the manager lock.
    router: Arc<StreamRouter>,
    /// Routes frames to the active segmented-dictation session; see
    /// [`DictationRouter`].
    dictation: Arc<DictationRouter>,
    /// True only while a transcribe-cpp `Stream` is actually in flight (set by
    /// the worker once `stream()` succeeds). Used for overlay/UI decisions.
    stream_active: Arc<AtomicBool>,
    /// Streaming uses four independent flags: router open = frames should route,
    /// worker active = no second worker may start, engine lease = engine is out
    /// of the mutex, stream active = UI should show a live session.
    ///
    /// Monotonic id source for stream workers; zero means "no worker".
    next_stream_worker_id: Arc<AtomicU64>,
    /// Nonzero while a stream worker exists, even if it has not leased the engine
    /// yet. This prevents a second worker from starting after finalize/cancel
    /// closes the router but before the first worker has fully exited.
    active_stream_worker: Arc<AtomicU64>,
    /// Nonzero while the streaming worker has taken the engine out of `engine`.
    /// `is_model_loaded()` consults this so the model still reports "loaded"
    /// while the worker holds it.
    active_engine_lease: Arc<AtomicU64>,
    /// Nonzero while a batch `transcribe` owns the engine (it takes the engine
    /// out of the mutex, same as the streaming worker). `is_model_loaded()`
    /// consults this so a queued segment's `ensure_model_loaded` does not
    /// mistake an in-use engine for an unloaded model and trigger a spurious
    /// full reload mid-transcription.
    batch_in_flight: Arc<AtomicUsize>,
    /// Serializes batch transcription on the single shared engine. The
    /// segmented dictation scheduler drives segments concurrently, but one
    /// engine can only run one transcription at a time; without this gate a
    /// second concurrent call finds the engine taken out of the mutex and
    /// fails with a misleading "model failed to load" error. Held for the
    /// whole engine usage so a concurrent caller waits for the engine rather
    /// than erroring.
    transcribe_gate: Arc<Mutex<()>>,
}

/// RAII bump of [`TranscriptionManager::batch_in_flight`] for as long as a
/// batch transcription owns the engine (taken out of the mutex), so
/// `is_model_loaded` still reports it as loaded while in use.
struct BatchLease<'a>(&'a AtomicUsize);

impl Drop for BatchLease<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl TranscriptionManager {
    pub fn new(app_handle: &AppHandle, model_manager: Arc<ModelManager>) -> Result<Self> {
        let manager = Self {
            engine: Arc::new(Mutex::new(None)),
            model_manager,
            app_handle: app_handle.clone(),
            current_model_id: Arc::new(Mutex::new(None)),
            last_activity: Arc::new(AtomicU64::new(Self::now_ms())),
            shutdown_signal: Arc::new(AtomicBool::new(false)),
            watcher_handle: Arc::new(Mutex::new(None)),
            is_loading: Arc::new(Mutex::new(false)),
            loading_condvar: Arc::new(Condvar::new()),
            reload_model_on_next_use: Arc::new(AtomicBool::new(false)),
            router: Arc::new(StreamRouter::new()),
            dictation: Arc::new(DictationRouter::new()),
            stream_active: Arc::new(AtomicBool::new(false)),
            next_stream_worker_id: Arc::new(AtomicU64::new(1)),
            active_stream_worker: Arc::new(AtomicU64::new(0)),
            active_engine_lease: Arc::new(AtomicU64::new(0)),
            batch_in_flight: Arc::new(AtomicUsize::new(0)),
            transcribe_gate: Arc::new(Mutex::new(())),
        };

        // Start the idle watcher
        {
            let app_handle_cloned = app_handle.clone();
            let manager_cloned = manager.clone();
            let shutdown_signal = manager.shutdown_signal.clone();
            let handle = thread::spawn(move || {
                debug!("Idle watcher thread started");
                while !shutdown_signal.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(10)); // Check every 10 seconds

                    // Check shutdown signal again after sleep
                    if shutdown_signal.load(Ordering::Relaxed) {
                        break;
                    }

                    let settings = get_settings(&app_handle_cloned);
                    let timeout = settings.model_unload_timeout;

                    // Skip Immediately — that variant is handled by
                    // maybe_unload_immediately() after each transcription.
                    // Treating it as 0s here would unload the model mid-recording.
                    if timeout == ModelUnloadTimeout::Immediately {
                        continue;
                    }

                    // While recording, keep the idle timer fresh so the
                    // model is never unloaded mid-session.
                    let is_recording = app_handle_cloned
                        .try_state::<Arc<AudioRecordingManager>>()
                        .is_some_and(|a| a.is_recording())
                        // Listen sessions capture through their own engine,
                        // which AudioRecordingManager does not see; without
                        // this check the watcher unloads the model during a
                        // meeting pause and later segments fail.
                        || manager_cloned.listen_session_active();
                    if is_recording {
                        manager_cloned.touch_activity();
                        continue;
                    }

                    if let Some(limit_seconds) = timeout.to_seconds() {
                        let last = manager_cloned.last_activity.load(Ordering::Relaxed);
                        let now_ms = TranscriptionManager::now_ms();
                        let idle_ms = now_ms.saturating_sub(last);
                        let limit_ms = limit_seconds * 1000;

                        if idle_ms > limit_ms {
                            // idle -> unload
                            if manager_cloned.is_model_loaded() {
                                let unload_start = std::time::Instant::now();
                                info!(
                                    "Model idle for {}s (limit: {}s), unloading",
                                    idle_ms / 1000,
                                    limit_seconds
                                );
                                match manager_cloned.unload_model() {
                                    Ok(()) => {
                                        let unload_duration = unload_start.elapsed();
                                        info!(
                                            "Model unloaded due to inactivity (took {}ms)",
                                            unload_duration.as_millis()
                                        );
                                    }
                                    Err(e) => {
                                        error!("Failed to unload idle model: {}", e);
                                    }
                                }
                            }
                        }
                    }
                }
                debug!("Idle watcher thread shutting down gracefully");
            });
            *manager.watcher_handle.lock().unwrap() = Some(handle);
        }

        Ok(manager)
    }

    /// Lock the engine mutex, recovering from poison if a previous transcription panicked.
    fn lock_engine(&self) -> MutexGuard<'_, Option<LoadedEngine>> {
        self.engine.lock().unwrap_or_else(|poisoned| {
            warn!("Engine mutex was poisoned by a previous panic, recovering");
            poisoned.into_inner()
        })
    }

    pub fn is_model_loaded(&self) -> bool {
        // The engine may be leased out — to the streaming worker or to an
        // in-flight batch transcription — rather than sitting in the mutex.
        // It's still loaded, just in use, so report true.
        self.lock_engine().is_some()
            || self.active_engine_lease.load(Ordering::Acquire) != 0
            || self.batch_in_flight.load(Ordering::Acquire) != 0
    }

    /// Accelerator changes should not disturb the current transcription. Mark
    /// the cached engine stale; the next model-use path reloads it with the
    /// latest settings.
    pub fn reload_model_on_next_use(&self) {
        self.reload_model_on_next_use.store(true, Ordering::Release);
    }

    /// Atomically check whether a model load is in progress and, if not, mark
    /// one as starting. Returns a [`LoadingGuard`] whose [`Drop`] impl will
    /// clear the flag and wake waiters. Returns `None` if a load is already in
    /// progress.
    pub fn try_start_loading(&self) -> Option<LoadingGuard> {
        let mut is_loading = self.is_loading.lock().unwrap();
        if *is_loading {
            return None;
        }
        *is_loading = true;
        Some(LoadingGuard {
            is_loading: self.is_loading.clone(),
            loading_condvar: self.loading_condvar.clone(),
        })
    }

    pub fn unload_model(&self) -> Result<()> {
        let unload_start = std::time::Instant::now();
        debug!("Starting to unload model");

        {
            let mut engine = self.lock_engine();
            // Dropping the engine frees all resources
            *engine = None;
        }
        {
            let mut current_model = self.current_model_id.lock().unwrap();
            *current_model = None;
        }

        // Emit unloaded event
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "unloaded".to_string(),
                model_id: None,
                model_name: None,
                error: None,
            },
        );

        let unload_duration = unload_start.elapsed();
        debug!(
            "Model unloaded manually (took {}ms)",
            unload_duration.as_millis()
        );
        Ok(())
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    /// Reset the idle timer to now.
    fn touch_activity(&self) {
        self.last_activity.store(Self::now_ms(), Ordering::Relaxed);
    }

    /// Whether a Listen session (meeting/lecture/dictation) is currently
    /// holding the engine — recording, paused, or draining at stop time.
    /// Listen capture runs on its own engine (`listen::SessionManager`),
    /// not through `AudioRecordingManager`, so the unload paths must check
    /// this separately; otherwise the model is unloaded mid-session and
    /// every later segment fails with "Model is not loaded for
    /// transcription."
    fn listen_session_active(&self) -> bool {
        use crate::listen::session::{SessionManager, SessionState};
        self.app_handle
            .try_state::<SessionManager>()
            .is_some_and(|s| {
                matches!(
                    s.state(),
                    SessionState::Recording | SessionState::Paused | SessionState::Finalizing
                )
            })
    }

    /// Unloads the model immediately if the setting is enabled and the model is loaded
    pub fn maybe_unload_immediately(&self, context: &str) {
        let settings = get_settings(&self.app_handle);
        if settings.model_unload_timeout == ModelUnloadTimeout::Immediately
            && self.is_model_loaded()
            // A Listen session needs the engine warm between queued
            // segments; unloading here fails every subsequent segment.
            && !self.listen_session_active()
        {
            info!("Immediately unloading model after {}", context);
            if let Err(e) = self.unload_model() {
                warn!("Failed to immediately unload model: {}", e);
            }
        }
    }

    pub fn load_model(&self, model_id: &str) -> Result<()> {
        self.load_model_with_device(model_id, None)
    }

    /// Like [`load_model`](Self::load_model), but lets a caller hard-select the
    /// compute device for this one load by its `transcribe_cpp::devices()`
    /// registry index (the index shown by `--list-devices`). `None` keeps the
    /// persisted accelerator setting (which may be Auto). Only affects
    /// transcribe-cpp (whisper-family) models; the selection is not persisted.
    pub fn load_model_with_device(
        &self,
        model_id: &str,
        device_index: Option<usize>,
    ) -> Result<()> {
        apply_accelerator_settings(&self.app_handle);

        let load_start = std::time::Instant::now();
        debug!("Starting to load model: {}", model_id);

        // Emit loading started event
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "loading_started".to_string(),
                model_id: Some(model_id.to_string()),
                model_name: None,
                error: None,
            },
        );

        let model_info = match self.model_manager.get_model_info(model_id) {
            Some(model_info) => model_info,
            None => {
                let error_msg = format!("Model not found: {}", model_id);
                let _ = self.app_handle.emit(
                    "model-state-changed",
                    ModelStateEvent {
                        event_type: "loading_failed".to_string(),
                        model_id: Some(model_id.to_string()),
                        model_name: None,
                        error: Some(error_msg.clone()),
                    },
                );
                return Err(anyhow::anyhow!(error_msg));
            }
        };

        // Every failure after loading starts must emit a terminal event so the
        // frontend can never remain in its loading state.
        let emit_loading_failed = |error_msg: &str| {
            let _ = self.app_handle.emit(
                "model-state-changed",
                ModelStateEvent {
                    event_type: "loading_failed".to_string(),
                    model_id: Some(model_id.to_string()),
                    model_name: Some(model_info.name.clone()),
                    error: Some(error_msg.to_string()),
                },
            );
        };

        if !model_info.is_downloaded {
            let error_msg = "Model not downloaded";
            emit_loading_failed(error_msg);
            return Err(anyhow::anyhow!(error_msg));
        }

        let model_path = self
            .model_manager
            .get_model_path(model_id)
            .inspect_err(|error| emit_loading_failed(&error.to_string()))?;

        // Drop the current engine BEFORE building the new one so transcribe-cpp
        // frees the previous native context first — avoids holding two models at
        // once (peak memory on large GGUFs). Clear the id too: if the new load
        // fails, status should read "no loaded model", not the dropped engine.
        {
            let mut engine = self.lock_engine();
            *engine = None;
        }
        {
            let mut current_model = self.current_model_id.lock().unwrap();
            *current_model = None;
        }

        // Create appropriate engine based on model type

        let loaded_engine = match model_info.engine_type {
            EngineType::TranscribeCpp => {
                // The whisper backend is chosen at load time (transcribe-cpp has
                // no runtime global). With an explicit `device_index` (the
                // --device-index flag) hard-select that registered device;
                // otherwise re-read the persisted accelerator preference (so an
                // accelerator change marked for reload takes effect here).
                let (backend, device) = match device_index {
                    Some(index) => resolve_device_index(index).inspect_err(|e| {
                        emit_loading_failed(&e.to_string());
                    })?,
                    None => {
                        let settings = get_settings(&self.app_handle);
                        let accelerator = settings.transcribe_accelerator;
                        let device = resolve_gpu_device(
                            accelerator,
                            settings.transcribe_gpu_device.as_deref(),
                        );
                        // Backend::Auto accepts an exact GPU device. Without a
                        // valid exact device, backend selection handles the
                        // retired generic GPU state and host CPU guard.
                        let backend = if device.is_some() {
                            Backend::Auto
                        } else {
                            select_transcribe_backend(accelerator)
                        };
                        (backend, device)
                    }
                };
                let requested_device = device
                    .as_ref()
                    .map(transcribe_device_label)
                    .unwrap_or_else(|| "automatic".to_string());
                let model_options = ModelOptions { backend, device };
                let model = Model::load_with(&model_path, &model_options).map_err(|e| {
                    let error_msg = format!("Failed to load whisper model {}: {}", model_id, e);
                    emit_loading_failed(&error_msg);
                    anyhow::anyhow!(error_msg)
                })?;
                // The bound backend may differ from the request (e.g. CPU
                // fallback under Auto); log what actually loaded.
                let bound_backend = model.backend();
                let session = model.session().map_err(|e| {
                    let error_msg = format!(
                        "Failed to create session for whisper model {}: {}",
                        model_id, e
                    );
                    emit_loading_failed(&error_msg);
                    anyhow::anyhow!(error_msg)
                })?;
                // Reconcile the registry's advertised capabilities with the
                // loaded model's real ones (GGUF metadata) so badges/gating
                // reflect runtime truth, not the pre-download probe. The
                // load-completed event below triggers the frontend refresh.
                let caps = session.model().capabilities();
                self.model_manager.set_runtime_capabilities(
                    model_id,
                    caps.supports_streaming,
                    caps.supports_translate,
                    caps.supports_language_detect,
                    caps.languages.clone(),
                );
                let bound_device = model
                    .device()
                    .map(|device| transcribe_device_label(&device))
                    .unwrap_or_else(|_| "unknown".to_string());
                info!(
                    "Loaded whisper model '{}' (requested {:?}, requested device '{}', \
                     bound backend '{}', bound device '{}', supports_streaming={}, \
                     supports_translate={}, supports_language_detect={})",
                    model_id,
                    backend,
                    requested_device,
                    bound_backend,
                    bound_device,
                    caps.supports_streaming,
                    caps.supports_translate,
                    caps.supports_language_detect
                );
                LoadedEngine::TranscribeCpp(session)
            }
            EngineType::Parakeet => {
                let engine =
                    ParakeetModel::load(&model_path, &Quantization::Int8).map_err(|e| {
                        let error_msg =
                            format!("Failed to load parakeet model {}: {}", model_id, e);
                        emit_loading_failed(&error_msg);
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::Parakeet(engine)
            }
            EngineType::Moonshine => {
                let engine = MoonshineModel::load(
                    &model_path,
                    MoonshineVariant::Base,
                    &Quantization::default(),
                )
                .map_err(|e| {
                    let error_msg = format!("Failed to load moonshine model {}: {}", model_id, e);
                    emit_loading_failed(&error_msg);
                    anyhow::anyhow!(error_msg)
                })?;
                LoadedEngine::Moonshine(engine)
            }
            EngineType::MoonshineStreaming => {
                let engine = StreamingModel::load(&model_path, 0, &Quantization::default())
                    .map_err(|e| {
                        let error_msg = format!(
                            "Failed to load moonshine streaming model {}: {}",
                            model_id, e
                        );
                        emit_loading_failed(&error_msg);
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::MoonshineStreaming(engine)
            }
            EngineType::SenseVoice => {
                let engine =
                    SenseVoiceModel::load(&model_path, &Quantization::Int8).map_err(|e| {
                        let error_msg =
                            format!("Failed to load SenseVoice model {}: {}", model_id, e);
                        emit_loading_failed(&error_msg);
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::SenseVoice(engine)
            }
            EngineType::GigaAM => {
                let engine = GigaAMModel::load(&model_path, &Quantization::Int8).map_err(|e| {
                    let error_msg = format!("Failed to load gigaam model {}: {}", model_id, e);
                    emit_loading_failed(&error_msg);
                    anyhow::anyhow!(error_msg)
                })?;
                LoadedEngine::GigaAM(engine)
            }
            EngineType::Canary => {
                let engine = CanaryModel::load(&model_path, &Quantization::Int8).map_err(|e| {
                    let error_msg = format!("Failed to load canary model {}: {}", model_id, e);
                    emit_loading_failed(&error_msg);
                    anyhow::anyhow!(error_msg)
                })?;
                LoadedEngine::Canary(engine)
            }
            EngineType::Cohere => {
                let engine = CohereModel::load(&model_path, &Quantization::Int8).map_err(|e| {
                    let error_msg = format!("Failed to load cohere model {}: {}", model_id, e);
                    emit_loading_failed(&error_msg);
                    anyhow::anyhow!(error_msg)
                })?;
                LoadedEngine::Cohere(engine)
            }
        };

        // Update the current engine and model ID
        {
            let mut engine = self.lock_engine();
            *engine = Some(loaded_engine);
        }
        {
            let mut current_model = self.current_model_id.lock().unwrap();
            *current_model = Some(model_id.to_string());
        }

        // Reset idle timer so the watcher doesn't immediately unload a just-loaded model
        self.touch_activity();

        // Emit loading completed event
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "loading_completed".to_string(),
                model_id: Some(model_id.to_string()),
                model_name: Some(model_info.name.clone()),
                error: None,
            },
        );

        let load_duration = load_start.elapsed();
        info!(
            "Successfully loaded transcription model: {} (took {}ms)",
            model_id,
            load_duration.as_millis()
        );
        Ok(())
    }

    /// Kicks off the model loading in a background thread if it's not already loaded
    pub fn initiate_model_load(&self) {
        let mut is_loading = self.is_loading.lock().unwrap();
        if *is_loading {
            return;
        }

        let reload_pending = self.reload_model_on_next_use.load(Ordering::Acquire);
        if !reload_pending && self.is_model_loaded() {
            return;
        }

        *is_loading = true;
        let self_clone = self.clone();
        thread::spawn(move || {
            if reload_pending {
                self_clone
                    .reload_model_on_next_use
                    .store(false, Ordering::Release);
            }
            let settings = get_settings(&self_clone.app_handle);
            if let Err(e) = self_clone.load_model(&settings.selected_model) {
                error!("Failed to load model: {}", e);
            }
            let mut is_loading = self_clone.is_loading.lock().unwrap();
            *is_loading = false;
            self_clone.loading_condvar.notify_all();
        });
    }

    /// Blocking guarantee that a transcription model is ready for use. Waits
    /// while another thread is loading, returns immediately if a model is
    /// already loaded and no reload is pending, otherwise performs one
    /// synchronous load (selected model with downloaded fallback). Failures
    /// propagate to the caller so session startup can abort cleanly.
    pub fn ensure_model_loaded(&self) -> Result<()> {
        ensure_model_loaded_with(
            &self.is_loading,
            &self.loading_condvar,
            &self.reload_model_on_next_use,
            || self.is_model_loaded(),
            || self.load_selected_or_fallback_model(),
        )
    }

    /// Synchronously load the selected model; if it cannot be loaded (not
    /// downloaded, corrupted files, unknown id), fall back to any downloaded
    /// model, preferring one that uses the same engine type as the selection.
    /// Never writes back to `selected_model` — the user's choice stays intact.
    fn load_selected_or_fallback_model(&self) -> Result<()> {
        let selected = get_settings(&self.app_handle).selected_model;
        if self.load_model(&selected).is_ok() {
            return Ok(());
        }
        let engine_type = self
            .model_manager
            .get_model_info(&selected)
            .map(|m| m.engine_type);
        match self.find_fallback_model(engine_type) {
            Some(fallback_id) => {
                warn!(
                    "Selected model '{}' is unavailable, falling back to downloaded model '{}'",
                    selected, fallback_id
                );
                self.load_model(&fallback_id)
            }
            None => Err(anyhow::anyhow!(
                "no downloaded transcription model available (selected model '{}' failed to load)",
                selected
            )),
        }
    }

    /// Two-pass scan of the model list: any downloaded model using the given
    /// engine type first, then any downloaded model at all.
    fn find_fallback_model(&self, engine_type: Option<EngineType>) -> Option<String> {
        select_fallback_model(&self.model_manager.get_available_models(), engine_type)
    }

    pub fn get_current_model(&self) -> Option<String> {
        let current_model = self.current_model_id.lock().unwrap();
        current_model.clone()
    }

    /// The compute backend the currently-loaded engine is bound to, for
    /// diagnostics (e.g. confirming `--device-index` actually bound a GPU rather
    /// than falling back to CPU/auto). transcribe-cpp (whisper-family) reports
    /// its real backend string; ONNX engines report "onnx"; `None` when no
    /// model is loaded.
    pub fn current_backend(&self) -> Option<String> {
        match self.lock_engine().as_ref() {
            Some(LoadedEngine::TranscribeCpp(session)) => {
                Some(session.model().backend().to_string())
            }
            Some(_) => Some("onnx".to_string()),
            None => None,
        }
    }

    /// Whether a live streaming run is currently in flight.
    pub fn is_streaming(&self) -> bool {
        self.stream_active.load(Ordering::Acquire)
    }

    /// Shared handle to the stream router, used by the audio recorder to feed
    /// real-time frames without going through Tauri state on every frame.
    pub fn stream_router(&self) -> Arc<StreamRouter> {
        Arc::clone(&self.router)
    }

    /// Whether the currently selected model can run the live streaming worker.
    /// Listen consults this before capture starts to pick its transcription
    /// source (streaming worker vs VAD-segmented batch pipeline).
    pub fn model_supports_streaming(&self) -> bool {
        self.get_current_model()
            .and_then(|id| self.model_manager.get_model_info(&id))
            .map(|info| info.supports_streaming)
            .unwrap_or(false)
    }

    /// Shared handle to the segmented-dictation router, used by the audio
    /// recorder to feed frames into the active dictation session.
    pub fn dictation_router(&self) -> Arc<DictationRouter> {
        Arc::clone(&self.dictation)
    }

    /// Begin a live streaming transcription on the held engine's session.
    /// Audio frames pushed via [`StreamRouter::feed`] (captured directly by the
    /// audio recorder) are decoded incrementally and emitted to the overlay as
    /// [`StreamTextEvent`].
    ///
    /// Non-blocking: spawns a worker that waits for any in-progress model load,
    /// verifies the model supports streaming, then begins the stream. If the
    /// model can't stream, the worker idles until finalize/cancel and reports
    /// `None` so the caller falls back to batch transcription. Frames sent
    /// before the stream begins queue on the channel and are not lost.
    pub fn start_stream(&self) {
        self.start_stream_inner(None, Self::now_ms() as i64);
    }

    /// Like [`Self::start_stream`], but also delivers every committed line on
    /// the returned channel, so a Rust-side caller (the Listen session
    /// pipeline) can persist exactly the text the overlay shows. `None` means
    /// a stream worker is already active and nothing was started.
    ///
    /// `base_epoch_ms` is the wall-clock epoch ms that the emitted
    /// [`StreamCaptionEvent`] timestamps are rebased onto, so the UI shows the
    /// same real time the session persists (the meeting's `started_at`).
    pub fn start_stream_with_lines(
        &self,
        base_epoch_ms: i64,
    ) -> Option<async_mpsc::UnboundedReceiver<StreamCommittedLine>> {
        let (tx, rx) = async_mpsc::unbounded_channel();
        if self.start_stream_inner(Some(tx), base_epoch_ms) {
            Some(rx)
        } else {
            None
        }
    }

    /// Shared start path; `lines` optionally attaches a Rust-side committed-line
    /// consumer. Returns whether a worker was actually spawned.
    fn start_stream_inner(
        &self,
        lines: Option<async_mpsc::UnboundedSender<StreamCommittedLine>>,
        base_epoch_ms: i64,
    ) -> bool {
        if self.router.is_open() || self.active_stream_worker.load(Ordering::Acquire) != 0 {
            warn!("start_stream called while a stream worker is already active");
            return false;
        }
        let worker_id = self.next_stream_worker_id.fetch_add(1, Ordering::Relaxed);
        if self
            .active_stream_worker
            .compare_exchange(0, worker_id, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            warn!("start_stream lost a race with another stream worker");
            return false;
        }
        self.router.set_lines_sink(lines);
        let rx = self.router.open();
        self.stream_active.store(false, Ordering::Release);

        let manager = self.clone();
        thread::spawn(move || {
            // A panic inside the streaming worker (engine glue, feed path, ...)
            // would kill the thread with output to stderr only, leaving the log
            // file silent while the session keeps running. Catch it here so the
            // failure lands in the log file; the worker's RAII guard still
            // cleans up router/lease/active flags during the unwind.
            if let Err(payload) =
                catch_unwind(AssertUnwindSafe(|| manager.run_stream_worker(rx, worker_id, base_epoch_ms)))
            {
                error!("stream worker panicked: {}", panic_payload_message(payload.as_ref()));
            }
        });
        true
    }

    fn run_stream_worker(&self, rx: mpsc::Receiver<StreamCmd>, worker_id: u64, base_epoch_ms: i64) {
        // The channel opened just before this worker spawned: frames queue
        // from here on, so it is the wall-clock origin of the perf backlog.
        let worker_started = Instant::now();
        // Absolute wall-clock base (epoch ms) added to the capture-relative
        // offsets when emitting [`StreamCaptionEvent`], so the live UI shows a
        // real clock time consistent with the persisted transcript.
        let base_epoch_ms = base_epoch_ms.max(0) as u64;
        let _worker = StreamWorkerGuard {
            worker_id,
            active_stream_worker: Arc::clone(&self.active_stream_worker),
            active_engine_lease: Arc::clone(&self.active_engine_lease),
            stream_active: Arc::clone(&self.stream_active),
            router: Arc::clone(&self.router),
        };
        // Wait for any in-progress model load to finish (start_stream races the
        // background load kicked off when recording starts).
        {
            let mut is_loading = self.is_loading.lock().unwrap();
            while *is_loading {
                is_loading = self.loading_condvar.wait(is_loading).unwrap();
            }
        }

        let model_id = self.get_current_model().unwrap_or_default();

        // Take the engine out of the mutex so we own it during streaming,
        // structurally excluding any concurrent batch transcription (which
        // transcribe-cpp's compute_lock would refuse anyway). Returned when the
        // worker exits, or dropped if the model was switched/unloaded mid-stream.
        if self
            .active_engine_lease
            .compare_exchange(0, worker_id, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            warn!("Live preview: another worker already holds the transcription engine");
            self.router.clear();
            drain_until_finalize(rx);
            return;
        }
        let mut engine = match self.lock_engine().take() {
            Some(e) => e,
            None => {
                info!(
                    "Live preview: model '{}' was unloaded before streaming could begin; \
                     falling back to batch transcription",
                    model_id
                );
                let _ = self.active_engine_lease.compare_exchange(
                    worker_id,
                    0,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                self.router.clear();
                drain_until_finalize(rx);
                return;
            }
        };

        // Only transcribe-cpp models expose streaming; ONNX engines fall back to
        // batch. The loaded session (not the ModelManager copy) is the source of
        // truth for run-path capabilities.
        let (supports_streaming, supports_translate, languages) = match &engine {
            LoadedEngine::TranscribeCpp(session) => {
                let model = session.model();
                let caps = model.capabilities();
                info!(
                    "Live preview: model '{}' arch='{}' variant='{}' supports_streaming={} \
                     supports_translate={} languages={:?}",
                    model_id,
                    model.arch(),
                    model.variant(),
                    caps.supports_streaming,
                    caps.supports_translate,
                    caps.languages,
                );
                (
                    caps.supports_streaming,
                    caps.supports_translate,
                    caps.languages,
                )
            }
            _ => {
                info!(
                    "Live preview: model '{}' is not a transcribe-cpp model; \
                     streaming is unavailable, using batch transcription",
                    model_id
                );
                (false, false, Vec::new())
            }
        };

        if !supports_streaming {
            self.return_engine(engine, &model_id);
            self.router.clear();
            drain_until_finalize(rx);
            return;
        }

        // Build run options mirroring the offline transcribe-cpp path: task +
        // language gated against what the model actually advertises.
        let settings = get_settings(&self.app_handle);
        let effective_language =
            effective_language_for_model(&settings, self.model_manager.as_ref(), &model_id);
        let run_plan = transcribe_cpp_run_plan(
            settings.translate_to_english,
            &effective_language,
            &languages,
            supports_translate,
        );
        let output_language = resolve_output_language_evidence(
            &settings,
            run_plan.language.as_deref(),
            &languages,
            run_plan.target_language.as_deref() == Some("en"),
        );
        let run_options = RunOptions {
            task: run_plan.task,
            language: run_plan.language,
            target_language: run_plan.target_language,
            ..Default::default()
        };

        // Run the stream on the held session. The Stream borrows the session
        // (and thus the engine) for its lifetime, so the feed/finalize loop
        // lives in a labeled block — when it exits, the borrow is released and
        // the engine can be moved into return_engine().
        //
        // Caption bookkeeping: `LineAssembler` cuts the stream's stable text
        // into sentence-shaped lines. The open line is rewritten in place
        // (`is_final=false`, same `line_id`) as text arrives; on a sentence
        // end, a pause or a length cap it is emitted FINAL, handed to the
        // Rust-side consumer, and `next_line_id` opens the next line.
        let mut finalize_reply: Option<mpsc::Sender<Option<FinalizedStreamText>>> = None;
        let mut finalize_result: Option<Option<FinalizedStreamText>> = None;
        // Why the feed loop ended; logged once the stream is over so a silent
        // worker death can always be traced to its exit reason in the log file.
        let mut exit_reason = "feed channel closed";
        let stream_started = 'stream: {
            let session = match &mut engine {
                LoadedEngine::TranscribeCpp(s) => s,
                _ => break 'stream false,
            };

            // Read the backend string before beginning the stream — the
            // `Stream` borrows `session` mutably for its lifetime, so we can't
            // call `session.model()` once it exists.
            let backend = session.model().backend();
            // Parakeet commits every decoded token natively, but transcribe-cpp's
            // committed prefix can stop advancing for the rest of the stream
            // (its token-concatenation check disagrees with the whitespace-
            // normalized full text), so lines are cut from the full text there.
            let cut_lines_from_full = session.model().arch() == "parakeet";

            // StreamOptions::default() uses CommitPolicy::Auto and lets the
            // family pick its own streaming strategy (no family-specific ext).
            let mut stream = match session.stream(&run_options, &StreamOptions::default()) {
                Ok(s) => s,
                Err(e) => {
                    error!("Failed to begin stream: {}", e);
                    break 'stream false;
                }
            };

            self.stream_active.store(true, Ordering::Release);
            self.touch_activity();
            info!(
                "Live streaming transcription started (model '{}', backend '{}')",
                model_id, backend
            );

            let mut next_line_id: u64 = 1;
            let mut lines = LineAssembler::new();

            // Initialise with an empty tentative line that rewrites in place
            // as audio arrives, so the overlay pill and meeting list can show
            // partial text within one feed interval.
            let _ = StreamCaptionEvent {
                line_id: next_line_id,
                speaker: String::new(),
                text: String::new(),
                start_ms: base_epoch_ms,
                is_final: false,
            }
            .emit(&self.app_handle);

            let mut perf = StreamPerf::new(worker_started);
            let mut feed_watch = FeedWatch::new();
            loop {
                // A session that feeds no audio for this long has lost its
                // capture tracks. Keep the stream open: capture can recover by
                // itself, and nothing restarts a stream that has ended. Tell
                // the UI instead, again on every further timeout.
                let cmd = match rx.recv_timeout(STREAM_FEED_STARVATION_TIMEOUT) {
                    Ok(cmd) => cmd,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if feed_watch.timed_out() {
                            warn!(
                                "stream worker received no audio for {STREAM_FEED_STARVATION_TIMEOUT:?}; \
                                 capture looks interrupted, keeping the stream open until it resumes"
                            );
                        }
                        self.announce_stall(true);
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                if matches!(cmd, StreamCmd::Feed(_)) {
                    if let Some(quiet) = feed_watch.fed() {
                        info!("stream worker audio resumed after {quiet:.1?} without audio");
                        self.announce_stall(false);
                    }
                }
                match cmd {
                    StreamCmd::Feed(pcm) => {
                        self.touch_activity();
                        perf.record_feed(pcm.len());
                        let feed_start = Instant::now();
                        match stream.feed(&pcm) {
                            Ok(update) => {
                                let feed_elapsed = feed_start.elapsed();
                                perf.record_compute(feed_elapsed);
                                perf.record_feed_latency(feed_elapsed, update.audio_committed_ms);
                                perf.record_update(
                                    update.revision,
                                    update.input_received_ms,
                                    update.audio_committed_ms,
                                    update.buffered_ms,
                                );
                                let audio_ms = update.audio_committed_ms.max(0) as u64;
                                if update.committed_changed || update.tentative_changed {
                                    let text = stream.text();
                                    perf.record_emit(text.committed.len(), text.tentative.len());
                                    self.emit_stream_text(&text.committed, &text.tentative);
                                    // Families with a real tentative tail keep
                                    // it out of final lines and only show it.
                                    let (stable, live_tail) = if cut_lines_from_full {
                                        (text.full.as_str(), "")
                                    } else {
                                        (text.committed.as_str(), text.tentative.as_str())
                                    };
                                    let finals = lines.update(stable, audio_ms);
                                    perf.record_lines(finals.len());
                                    self.emit_caption_lines(
                                        &mut next_line_id,
                                        base_epoch_ms,
                                        finals,
                                        &lines,
                                        live_tail,
                                    );
                                } else if let Some(line) = lines.tick(audio_ms) {
                                    // No new text: a pause may close the line.
                                    perf.record_lines(1);
                                    self.emit_caption_lines(
                                        &mut next_line_id,
                                        base_epoch_ms,
                                        vec![line],
                                        &lines,
                                        "",
                                    );
                                }
                                perf.maybe_log(self.router.sent_samples.load(Ordering::Relaxed));
                            }
                            Err(e) => {
                                perf.record_compute(feed_start.elapsed());
                                warn!("stream feed failed: {}", e);
                            }
                        }
                    }
                    StreamCmd::Finalize(reply) => {
                        let finalize_start = Instant::now();
                        let result = match stream.finalize() {
                            // After finalize the committed prefix holds the full
                            // text; display() = committed + tentative is the safe read.
                            Ok(update) => {
                                perf.record_compute(finalize_start.elapsed());
                                perf.record_update(
                                    update.revision,
                                    update.input_received_ms,
                                    update.audio_committed_ms,
                                    update.buffered_ms,
                                );

                                // Finalize settles the whole transcript, so the
                                // last lines are cut from the full text for
                                // every family. The trailing empty open line
                                // clears the UIs' "rewriting in place" style.
                                let flushed_text = stream.text().full;
                                let finals = lines
                                    .finish(&flushed_text, update.audio_committed_ms.max(0) as u64);
                                perf.record_lines(finals.len());
                                self.emit_caption_lines(
                                    &mut next_line_id,
                                    base_epoch_ms,
                                    finals,
                                    &lines,
                                    "",
                                );

                                // In auto mode the model's own LID is the best
                                // remaining evidence; the snapshot is only
                                // materialized when it can change the outcome.
                                let output_language = match &output_language {
                                    OutputLanguageEvidence::Unknown => {
                                        with_model_detected_language(
                                            OutputLanguageEvidence::Unknown,
                                            stream.snapshot().language,
                                        )
                                    }
                                    resolved => resolved.clone(),
                                };
                                Some(FinalizedStreamText {
                                    text: flushed_text,
                                    output_language,
                                    supported_languages: languages.clone(),
                                })
                            }
                            Err(e) => {
                                perf.record_compute(finalize_start.elapsed());
                                error!(
                                    "stream finalize failed: {}; falling back to batch transcription",
                                    e
                                );
                                None
                            }
                        };
                        let chars = match &result {
                            Some(finalized) => finalized.text.len(),
                            _ => 0,
                        };
                        perf.log_finalized(chars);
                        finalize_reply = Some(reply);
                        finalize_result = Some(result);
                        exit_reason = "finalize";
                        break;
                    }
                    StreamCmd::Cancel => {
                        stream.reset();
                        exit_reason = "cancel";
                        break;
                    }
                }
            }

            // Leaving mid-stall (pause, stop, cancel): clear the UI notice.
            if feed_watch.is_stalled() {
                self.announce_stall(false);
            }

            true
        };
        // `stream` + the `&mut engine` borrow are released here.

        if !stream_started {
            // Stream never began (model doesn't support streaming or begin
            // failed); drain so the finalize handshake still completes and the
            // caller falls back to batch transcription. Return the engine first
            // so the fallback can immediately use it.
            self.return_engine(engine, &model_id);
            drain_until_finalize(rx);
            return;
        }

        info!("Live streaming transcription ended ({exit_reason})");

        // Close the route before releasing the engine. After a Finalize or
        // Cancel this is a no-op (the channel is already taken/cleared); after
        // a disconnect exit it marks the route closed so `finalize_stream`
        // returns `Ok(None)` immediately instead of waiting out its reply
        // timeout on a worker that is already gone.
        self.router.clear();
        self.return_engine(engine, &model_id);
        if let (Some(reply), Some(result)) = (finalize_reply, finalize_result) {
            let _ = reply.send(result);
        }
        // `_worker` drops here, clearing this worker's active/lease flags after
        // the engine has been returned to the pool.
    }

    /// Return the leased engine to the mutex, unless the model was switched or
    /// unloaded during transcription (in which case the stale engine is dropped).
    fn return_engine(&self, engine: LoadedEngine, expected_model_id: &str) {
        let still_current =
            self.current_model_id.lock().unwrap().as_deref() == Some(expected_model_id);
        if still_current {
            *self.lock_engine() = Some(engine);
        } else {
            info!(
                "Model changed/unloaded during transcription; dropping stale engine (was '{}')",
                expected_model_id
            );
            // `engine` drops here, freeing its resources.
        }
    }

    /// Flush the active stream and return its final, post-filtered text.
    ///
    /// `Ok(None)` means no usable stream was active and the caller may fall back
    /// to batch transcription. `Err` means finalize itself failed or timed out.
    /// A timeout may still leave the worker holding the engine, so callers
    /// should surface it instead of immediately starting a batch fallback.
    pub fn finalize_stream(&self) -> Result<Option<String>> {
        let Some(tx) = self.router.take() else {
            return Ok(None);
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if tx.send(StreamCmd::Finalize(reply_tx)).is_err() {
            return Ok(None);
        }
        let finalized = match reply_rx.recv_timeout(STREAM_FINALIZE_REPLY_TIMEOUT) {
            Ok(Some(finalized)) => finalized,
            Ok(None) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.stream_active.store(false, Ordering::Release);
                return Err(anyhow::anyhow!(
                    "Timed out waiting {:?} for live transcription to finalize",
                    STREAM_FINALIZE_REPLY_TIMEOUT
                ));
            }
        };

        let settings = get_settings(&self.app_handle);
        // Streaming models do not receive a decode prompt, so custom words
        // always go through the shared fuzzy post-correction path.
        let filtered = post_process_transcription_text(
            finalized.text,
            &settings,
            false,
            &finalized.output_language,
            &finalized.supported_languages,
        );

        self.maybe_unload_immediately("streaming transcription");
        Ok(Some(filtered))
    }

    /// Abandon any active stream without producing text (e.g. on cancel).
    pub fn cancel_stream(&self) {
        if let Some(tx) = self.router.take() {
            let _ = tx.send(StreamCmd::Cancel);
        }
        self.stream_active.store(false, Ordering::Release);
    }

    /// Open a VAD-segmented dictation session and start routing recorder
    /// frames into it via [`DictationRouter::feed`]. The pipeline closes a
    /// segment on sustained silence (or the hard [`DICTATION_MAX_SEGMENT_MS`]
    /// cap) and transcribes each closed segment while recording continues,
    /// instead of holding the whole recording for one batch pass at the end.
    pub fn start_dictation_session(&self) -> Result<()> {
        // Fail fast (and clearly) when no usable model exists; otherwise every
        // segment would fail individually and its audio would be lost.
        self.ensure_model_loaded()?;

        let vad_factory: VadFactory = {
            let app_handle = self.app_handle.clone();
            Arc::new(move || {
                let backend = get_settings(&app_handle).vad_backend;
                create_vad_detector(backend, &app_handle)
            })
        };
        let tm = self.clone();
        let transcriber: SegmentTranscriber = Arc::new(move |pcm: Vec<f32>| {
            tm.transcribe(pcm).map_err(|e| TranscribeError {
                message: format!("{e:#}"),
                retryable: true,
            })
        });

        let (event_tx, event_rx) = async_mpsc::channel(DICTATION_EVENT_CAPACITY);
        let session = ExternalAudioSession::start(
            SessionOptions {
                endpoint_silence_ms: DICTATION_ENDPOINT_SILENCE_MS,
                // Dictation has no chapter-boundary concept.
                chapter_silence_ms: None,
                max_segment_ms: Some(DICTATION_MAX_SEGMENT_MS),
            },
            &[TrackId::Mic],
            vad_factory,
            transcriber,
            // LLM post-processing runs once on the joined text in the stop
            // flow, preserving cross-segment context (same as batch dictation).
            None,
            event_tx,
        )?;
        self.dictation.open(session, event_rx);
        info!(
            "Segmented dictation session opened (endpoint silence {} ms, max segment {} ms)",
            DICTATION_ENDPOINT_SILENCE_MS, DICTATION_MAX_SEGMENT_MS
        );
        Ok(())
    }

    /// Close the segmented dictation session and return the joined text.
    /// `Ok(None)` when no segmented session was active, so the caller can fall
    /// back to the plain batch path. Blocks until every open segment has been
    /// flushed and transcribed; failed segments are logged and their text is
    /// skipped rather than losing the rest of the recording.
    pub async fn finalize_dictation(&self) -> Result<Option<String>> {
        let Some((session, mut events)) = self.dictation.take() else {
            return Ok(None);
        };
        // Flush open segments and wait for the scheduler to deliver every
        // pending final, then drain the event channel to its close.
        session.stop().await;
        let mut segments: Vec<String> = Vec::new();
        while let Some(event) = events.recv().await {
            match event {
                SessionEvent::Transcript(segment) => {
                    // Chapter markers carry no text (and dictation never
                    // enables them); skip empties defensively.
                    if !segment.text.trim().is_empty() {
                        info!(
                            "Dictation segment [{}-{} ms] transcribed: {} chars",
                            segment.start_ms,
                            segment.end_ms,
                            segment.text.trim().chars().count()
                        );
                        segments.push(segment.text);
                    }
                }
                SessionEvent::Failed(failed) => {
                    error!(
                        "Dictation segment [{}-{} ms] failed: {}",
                        failed.start_ms, failed.end_ms, failed.error
                    );
                }
            }
        }
        self.maybe_unload_immediately("segmented dictation");
        Ok(Some(join_segment_texts(&segments)))
    }

    /// Abandon any active segmented dictation session without producing text
    /// (cancel paths). Dropping the route shuts the pipeline down.
    pub fn cancel_dictation(&self) {
        self.dictation.cancel();
    }

    /// Emit a working-phase event to the streaming overlay (spinner + label).
    pub fn emit_stream_working(&self, kind: StreamWorkKind) {
        let _ = StreamPhaseEvent {
            phase: StreamPhase::Working,
            kind: Some(kind),
        }
        .emit(&self.app_handle);
    }

    /// Tells every sink that the live stream lost (`true`) or regained its audio
    /// feed: the UIs through `StreamStallEvent`, and the tray icon.
    fn announce_stall(&self, stalled: bool) {
        let _ = StreamStallEvent { stalled }.emit(&self.app_handle);
        crate::tray::set_audio_stalled(&self.app_handle, stalled);
    }

    fn emit_stream_text(&self, committed: &str, tentative: &str) {
        let _ = StreamTextEvent {
            committed: committed.to_string(),
            tentative: tentative.to_string(),
        }
        .emit(&self.app_handle);
    }

    /// Emit lines that just became final (UI caption + the Rust-side line
    /// consumer, so Listen persists exactly what was shown), then rewrite the
    /// open line in place. `live_tail` is display-only tentative text.
    fn emit_caption_lines(
        &self,
        next_line_id: &mut u64,
        base_epoch_ms: u64,
        finals: Vec<FinalLine>,
        lines: &LineAssembler,
        live_tail: &str,
    ) {
        // The streaming path receives no decode prompt, so custom words are
        // applied to every final line here — the same fuzzy post-correction
        // `finalize_stream` runs on the aggregate. Correcting the text before
        // emission keeps the UI caption and the persisted committed line
        // identical, preserving Listen's "persist exactly what was shown".
        let settings = get_settings(&self.app_handle);
        for line in finals {
            let text = if settings.custom_words.is_empty() {
                line.text
            } else {
                apply_custom_words(
                    &line.text,
                    &settings.custom_words,
                    settings.word_correction_threshold,
                )
            };
            let _ = StreamCaptionEvent {
                line_id: *next_line_id,
                speaker: String::new(),
                text: text.clone(),
                start_ms: base_epoch_ms + line.start_ms,
                is_final: true,
            }
            .emit(&self.app_handle);
            self.router.emit_line(StreamCommittedLine {
                start_ms: line.start_ms,
                audio_ms: line.end_ms,
                text,
            });
            *next_line_id = next_line_id.saturating_add(1);
        }
        let (open, open_start_ms) = lines.open_line();
        let _ = StreamCaptionEvent {
            line_id: *next_line_id,
            speaker: String::new(),
            text: format!("{open}{live_tail}").trim().to_string(),
            start_ms: base_epoch_ms + open_start_ms,
            is_final: false,
        }
        .emit(&self.app_handle);
    }

    pub fn transcribe(&self, audio: Vec<f32>) -> Result<String> {
        #[cfg(debug_assertions)]
        if std::env::var("HANDY_FORCE_TRANSCRIPTION_FAILURE").is_ok() {
            return Err(anyhow::anyhow!(
                "Simulated transcription failure (HANDY_FORCE_TRANSCRIPTION_FAILURE)"
            ));
        }

        // Update last activity timestamp
        self.touch_activity();

        let st = std::time::Instant::now();
        let audio_len = audio.len();

        debug!("Audio vector length: {}", audio_len);

        if audio.is_empty() {
            debug!("Empty audio vector");
            self.maybe_unload_immediately("empty audio");
            return Ok(String::new());
        }

        // Hold the gate for the whole engine usage so concurrent callers
        // (the segmented dictation scheduler drives segments in parallel)
        // wait for the engine instead of finding it taken out of the mutex
        // and failing. Recover from a poisoned gate: it guards no data.
        let _gate = self
            .transcribe_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // Check if model is loaded, if not try to load it
        {
            // If the model is loading, wait for it to complete.
            let mut is_loading = self.is_loading.lock().unwrap();
            while *is_loading {
                is_loading = self.loading_condvar.wait(is_loading).unwrap();
            }

            let engine_guard = self.lock_engine();
            if engine_guard.is_none() {
                return Err(anyhow::anyhow!("Model is not loaded for transcription."));
            }
        }

        // Get current settings for configuration
        let settings = get_settings(&self.app_handle);

        // Validate selected language against the model's supported languages.
        // If the language isn't supported, fall back to "auto" to prevent errors.
        // Validate against the model that's actually loaded (which can differ
        // from settings.selected_model when a caller loaded a specific model —
        // e.g. the --transcribe-file path's --model), not the persisted
        // selection.
        let active_model = self
            .get_current_model()
            .unwrap_or_else(|| settings.selected_model.clone());
        // Resolve the persisted language *intent* into the language this model
        // will actually use. The coercion is capability-aware (a must-pick model
        // never receives "auto") and computed fresh here — it is never written
        // back to settings, so the intent survives switching models and back.
        let validated_language =
            effective_language_for_model(&settings, self.model_manager.as_ref(), &active_model);
        if validated_language != settings.selected_language {
            debug!(
                "Language intent '{}' resolved to '{}' for model '{}'",
                settings.selected_language, validated_language, active_model
            );
        }

        // Whether the loaded transcribe-cpp model advertises
        // Feature::InitialPrompt. Informational (logged below); the whisper
        // run extension and the fuzzy-correction skip are gated on
        // `model_is_whisper` instead, since non-whisper archs can advertise
        // the feature while rejecting the whisper-kind extension.
        let mut model_takes_initial_prompt = false;
        // Whether the loaded model is actually whisper-family (arch string).
        // Non-whisper archs (e.g. Voxtral Small) can advertise
        // Feature::InitialPrompt yet reject the whisper-kind run extension
        // with INVALID_ARG, so the whisper extension must be gated on the
        // arch, not on the feature (see #1601).
        let mut model_is_whisper = false;

        // Perform transcription with the appropriate engine.
        // We use catch_unwind to prevent engine panics from poisoning the mutex,
        // which would make the app hang indefinitely on subsequent operations.
        let (result, output_language, model_languages) = {
            let mut engine_guard = self.lock_engine();

            // Take the engine out so we own it during transcription.
            // If the engine panics, we simply don't put it back (effectively unloading it)
            // instead of poisoning the mutex.
            let mut engine = match engine_guard.take() {
                Some(e) => e,
                None => {
                    // The engine was present at the earlier check, so it can
                    // only be gone here if it was unloaded concurrently (idle
                    // watcher / manual unload) between the two locks. Concurrent
                    // batch transcription is excluded by `transcribe_gate`.
                    return Err(anyhow::anyhow!(
                        "Transcription model was unloaded before this segment could be transcribed."
                    ));
                }
            };

            // Release the lock before transcribing — no mutex held during the engine call
            drop(engine_guard);

            // Announce the lease so a queued segment's `ensure_model_loaded`
            // sees the model as loaded instead of reloading it mid-run.
            self.batch_in_flight.fetch_add(1, Ordering::AcqRel);
            let _batch_lease = BatchLease(&self.batch_in_flight);

            // Probe live transcribe-cpp capabilities once (cheap GGUF-metadata
            // reads); the loaded session is the source of truth, not the
            // ModelManager copy. The whisper run extension is kind-tagged, so
            // non-whisper archs (parakeet, voxtral, …) reject it with
            // INVALID_ARG; attach it — and translate — only where supported.
            let mut model_supports_translate = false;
            let mut model_languages = self
                .model_manager
                .get_model_info(&active_model)
                .map(|info| info.supported_languages)
                .unwrap_or_default();
            let mut output_was_translated = false;
            let mut applied_language_hint: Option<String> = None;
            let mut model_detected_language: Option<String> = None;
            if let LoadedEngine::TranscribeCpp(session) = &engine {
                let model = session.model();
                let caps = model.capabilities();
                model_takes_initial_prompt = model.supports(Feature::InitialPrompt);
                model_is_whisper = model.arch() == "whisper";
                model_supports_translate = caps.supports_translate;
                model_languages = caps.languages;
                debug!(
                    "transcribe-cpp model '{}' on '{}': initial_prompt={}, translate={}, languages={:?}",
                    settings.selected_model,
                    model.backend(),
                    model_takes_initial_prompt,
                    model_supports_translate,
                    model_languages
                );
            }

            let transcribe_result = catch_unwind(AssertUnwindSafe(|| -> Result<String> {
                match &mut engine {
                    LoadedEngine::TranscribeCpp(session) => {
                        // Custom words become the initial prompt ONLY for models
                        // that accept one (whisper family). Attaching the
                        // whisper run extension to a non-whisper arch is rejected
                        // with INVALID_ARG, so skip it there and let the fuzzy
                        // post-correction handle custom words instead.
                        let family = if settings.custom_words.is_empty() || !model_is_whisper {
                            None
                        } else {
                            Some(RunExtension::Whisper(WhisperRunOptions {
                                initial_prompt: Some(settings.custom_words.join(", ")),
                                ..Default::default()
                            }))
                        };

                        let run_plan = transcribe_cpp_run_plan(
                            settings.translate_to_english,
                            &validated_language,
                            &model_languages,
                            model_supports_translate,
                        );
                        output_was_translated = run_plan.target_language.as_deref() == Some("en");
                        applied_language_hint = run_plan.language.clone();

                        let run_options = RunOptions {
                            task: run_plan.task,
                            language: run_plan.language,
                            target_language: run_plan.target_language,
                            family,
                            ..Default::default()
                        };

                        debug!(
                            "transcribe-cpp run: task={:?}, language={:?}, initial_prompt={}",
                            run_options.task,
                            run_options.language,
                            run_options.family.is_some()
                        );

                        session
                            .run(&audio, &run_options)
                            .map(|t| {
                                // Whisper's audio-based LID (auto mode only;
                                // `None` when a language hint was passed).
                                model_detected_language = t.language;
                                t.text
                            })
                            .map_err(|e| {
                                anyhow::anyhow!("transcribe-cpp transcription failed: {}", e)
                            })
                    }
                    LoadedEngine::Parakeet(parakeet_engine) => {
                        let params = ParakeetParams {
                            timestamp_granularity: Some(TimestampGranularity::Segment),
                            ..Default::default()
                        };
                        parakeet_engine
                            .transcribe_with(&audio, &params)
                            .map(|r| r.text)
                            .map_err(|e| anyhow::anyhow!("Parakeet transcription failed: {}", e))
                    }
                    LoadedEngine::Moonshine(moonshine_engine) => moonshine_engine
                        .transcribe(&audio, &TranscribeOptions::default())
                        .map(|r| r.text)
                        .map_err(|e| anyhow::anyhow!("Moonshine transcription failed: {}", e)),
                    LoadedEngine::MoonshineStreaming(streaming_engine) => streaming_engine
                        .transcribe(&audio, &TranscribeOptions::default())
                        .map(|r| r.text)
                        .map_err(|e| {
                            anyhow::anyhow!("Moonshine streaming transcription failed: {}", e)
                        }),
                    LoadedEngine::SenseVoice(sense_voice_engine) => {
                        let language = match normalize_cjk_language(&validated_language) {
                            "zh" => Some("zh".to_string()),
                            "en" => Some("en".to_string()),
                            "ja" => Some("ja".to_string()),
                            "ko" => Some("ko".to_string()),
                            "yue" => Some("yue".to_string()),
                            _ => None,
                        };
                        applied_language_hint = language.clone();
                        let params = SenseVoiceParams {
                            language,
                            use_itn: Some(true),
                        };
                        sense_voice_engine
                            .transcribe_with(&audio, &params)
                            .map(|r| r.text)
                            .map_err(|e| anyhow::anyhow!("SenseVoice transcription failed: {}", e))
                    }
                    LoadedEngine::GigaAM(gigaam_engine) => gigaam_engine
                        .transcribe(&audio, &TranscribeOptions::default())
                        .map(|r| r.text)
                        .map_err(|e| anyhow::anyhow!("GigaAM transcription failed: {}", e)),
                    LoadedEngine::Canary(canary_engine) => {
                        output_was_translated = settings.translate_to_english;
                        let lang = if validated_language == "auto" {
                            None
                        } else {
                            Some(validated_language.clone())
                        };
                        applied_language_hint = lang.clone();
                        let options = TranscribeOptions {
                            language: lang,
                            translate: settings.translate_to_english,
                            ..Default::default()
                        };
                        canary_engine
                            .transcribe(&audio, &options)
                            .map(|r| r.text)
                            .map_err(|e| anyhow::anyhow!("Canary transcription failed: {}", e))
                    }
                    LoadedEngine::Cohere(cohere_engine) => {
                        let lang = if validated_language == "auto" {
                            None
                        } else {
                            Some(normalize_cjk_language(&validated_language).to_string())
                        };
                        applied_language_hint = lang.clone();
                        let options = TranscribeOptions {
                            language: lang,
                            ..Default::default()
                        };
                        cohere_engine
                            .transcribe(&audio, &options)
                            .map(|r| r.text)
                            .map_err(|e| anyhow::anyhow!("Cohere transcription failed: {}", e))
                    }
                }
            }));

            let text = match transcribe_result {
                Ok(inner_result) => {
                    // Success or normal error: return the engine unless a model
                    // switch/unload invalidated it while it was in use.
                    self.return_engine(engine, &active_model);
                    inner_result?
                }
                Err(panic_payload) => {
                    // Engine panicked — do NOT put it back (it's in an unknown state).
                    // The engine is dropped here, effectively unloading it.
                    let panic_msg = panic_payload_message(panic_payload.as_ref());
                    error!(
                        "Transcription engine panicked: {}. Model has been unloaded.",
                        panic_msg
                    );

                    // Clear the model ID so it will be reloaded on next attempt
                    {
                        let mut current_model = self
                            .current_model_id
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        *current_model = None;
                    }

                    let _ = self.app_handle.emit(
                        "model-state-changed",
                        ModelStateEvent {
                            event_type: "unloaded".to_string(),
                            model_id: None,
                            model_name: None,
                            error: Some(format!("Engine panicked: {}", panic_msg)),
                        },
                    );

                    return Err(anyhow::anyhow!(
                        "Transcription engine panicked: {}. The model has been unloaded and will reload on next attempt.",
                        panic_msg
                    ));
                }
            };

            let output_language = with_model_detected_language(
                resolve_output_language_evidence(
                    &settings,
                    applied_language_hint.as_deref(),
                    &model_languages,
                    output_was_translated,
                ),
                model_detected_language,
            );
            debug!("Output language evidence: {:?}", output_language);

            (text, output_language, model_languages)
        };

        // Apply fuzzy word correction if custom words are configured — UNLESS the
        // words were already handed to the model as an initial prompt (whisper
        // family). We don't pass a prompt to non-whisper models (it requires the
        // whisper-kind run extension), so they still get fuzzy correction here,
        // same as the ONNX engines.
        let filtered_result = post_process_transcription_text(
            result,
            &settings,
            model_is_whisper,
            &output_language,
            &model_languages,
        );

        let et = std::time::Instant::now();
        let translation_note = if settings.translate_to_english {
            " (translated)"
        } else {
            ""
        };
        // Real-time factor. Input PCM is 16 kHz mono, so audio length in seconds
        // is samples / 16000. `speedup` is audio_secs / elapsed_secs — e.g. 4.00x
        // means transcribed 4x faster than real time
        let elapsed_secs = (et - st).as_secs_f64();
        let audio_secs = audio_len as f64 / 16_000.0;
        let speedup = real_time_factor(audio_secs, elapsed_secs);
        info!(
            "Transcription completed in {:.2}s for {:.2}s of audio ({:.2}x real-time){}",
            elapsed_secs, audio_secs, speedup, translation_note
        );

        let final_result = filtered_result;

        if final_result.is_empty() {
            info!("Transcription result is empty");
        } else {
            info!(
                "Transcription result: {}",
                crate::utils::redact_text(&final_result)
            );
        }

        self.maybe_unload_immediately("transcription");

        Ok(final_result)
    }
}

struct StreamPerf {
    /// Wall-clock origin of the stream (the command channel opening).
    started: Instant,
    feed_count: u64,
    emit_count: u64,
    streamed_samples: u64,
    stream_compute_elapsed: Duration,
    last_log: Instant,
    latest_revision: i32,
    latest_input_received_ms: i64,
    latest_audio_committed_ms: i64,
    latest_buffered_ms: i64,
    latest_committed_bytes: usize,
    latest_tentative_bytes: usize,
    first_chunk_logged: bool,
    /// Caption lines emitted final so far.
    final_lines: u64,
}

impl StreamPerf {
    fn new(started: Instant) -> Self {
        Self {
            started,
            feed_count: 0,
            emit_count: 0,
            streamed_samples: 0,
            stream_compute_elapsed: Duration::ZERO,
            last_log: Instant::now(),
            latest_revision: 0,
            latest_input_received_ms: 0,
            latest_audio_committed_ms: 0,
            latest_buffered_ms: 0,
            latest_committed_bytes: 0,
            latest_tentative_bytes: 0,
            first_chunk_logged: false,
            final_lines: 0,
        }
    }

    fn record_lines(&mut self, finals: usize) {
        self.final_lines += finals as u64;
    }

    fn record_feed(&mut self, samples: usize) {
        self.feed_count += 1;
        self.streamed_samples += samples as u64;
    }

    fn record_compute(&mut self, elapsed: Duration) {
        self.stream_compute_elapsed += elapsed;
    }

    /// Per-feed latency diagnostics: the first feed that ran a model chunk
    /// (GPU pipeline warmup) and any other feed over the slow threshold.
    fn record_feed_latency(&mut self, elapsed: Duration, audio_committed_ms: i64) {
        if !self.first_chunk_logged && audio_committed_ms > 0 {
            self.first_chunk_logged = true;
            info!(
                "Live preview first chunk: feed took {}ms, audio_committed={}ms, \
                 {:.2}s after stream start, {} frames fed",
                elapsed.as_millis(),
                audio_committed_ms,
                self.started.elapsed().as_secs_f64(),
                self.feed_count,
            );
        } else if elapsed > STREAM_SLOW_FEED_THRESHOLD {
            info!(
                "Live preview slow feed: {}ms at audio_committed={}ms, backlog={:.2}s",
                elapsed.as_millis(),
                audio_committed_ms,
                self.backlog_secs(),
            );
        }
    }

    fn record_update(
        &mut self,
        revision: i32,
        input_received_ms: i64,
        audio_committed_ms: i64,
        buffered_ms: i64,
    ) {
        self.latest_revision = revision;
        self.latest_input_received_ms = input_received_ms;
        self.latest_audio_committed_ms = audio_committed_ms;
        self.latest_buffered_ms = buffered_ms;
    }

    fn record_emit(&mut self, committed_bytes: usize, tentative_bytes: usize) {
        self.emit_count += 1;
        self.latest_committed_bytes = committed_bytes;
        self.latest_tentative_bytes = tentative_bytes;
    }

    /// `sent_samples`: samples the router has sent since the stream opened.
    fn maybe_log(&mut self, sent_samples: u64) {
        if self.last_log.elapsed() < STREAM_PERF_LOG_INTERVAL {
            return;
        }

        let audio_secs = self.audio_secs();
        let compute_secs = self.compute_secs();
        debug!(
            "Live preview perf: {:.2}s streamed audio, {:.2}s model compute ({:.2}x real-time), \
             input_received={:.2}s, committed_audio={:.2}s, buffered={}ms, revision={}, \
             {} frames fed, {} updates emitted, backlog={:.2}s (wall-fed), queued={:.2}s, \
             committed_bytes={}, tentative_bytes={}, final_lines={}",
            audio_secs,
            compute_secs,
            real_time_factor(audio_secs, compute_secs),
            self.latest_input_received_ms as f64 / 1000.0,
            self.latest_audio_committed_ms as f64 / 1000.0,
            self.latest_buffered_ms,
            self.latest_revision,
            self.feed_count,
            self.emit_count,
            self.backlog_secs(),
            sent_samples.saturating_sub(self.streamed_samples) as f64 / 16_000.0,
            self.latest_committed_bytes,
            self.latest_tentative_bytes,
            self.final_lines,
        );
        self.last_log = Instant::now();
    }

    fn log_finalized(&self, chars: usize) {
        let audio_secs = self.audio_secs();
        let compute_secs = self.compute_secs();
        info!(
            "Live preview finalized in {:.2}s model compute for {:.2}s streamed audio ({:.2}x real-time): \
             input_received={:.2}s, committed_audio={:.2}s, buffered={}ms, revision={}, \
             {} frames fed, {} updates emitted, {} final lines, {} chars",
            compute_secs,
            audio_secs,
            real_time_factor(audio_secs, compute_secs),
            self.latest_input_received_ms as f64 / 1000.0,
            self.latest_audio_committed_ms as f64 / 1000.0,
            self.latest_buffered_ms,
            self.latest_revision,
            self.feed_count,
            self.emit_count,
            self.final_lines,
            chars
        );
    }

    fn audio_secs(&self) -> f64 {
        self.streamed_samples as f64 / 16_000.0
    }

    fn compute_secs(&self) -> f64 {
        self.stream_compute_elapsed.as_secs_f64()
    }

    /// Wall-clock time since the stream opened minus the audio fed so far.
    fn backlog_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64() - self.audio_secs()
    }
}

fn real_time_factor(audio_secs: f64, compute_secs: f64) -> f64 {
    if compute_secs > 0.0 {
        audio_secs / compute_secs
    } else {
        0.0
    }
}

fn normalize_cjk_language(language: &str) -> &str {
    match language {
        "zh-Hans" | "zh-Hant" => "zh",
        other => other,
    }
}

/// Resolve the persisted language intent into the language a specific model can
/// use without writing the coerced value back to settings.
fn effective_language_for_model(
    settings: &AppSettings,
    model_manager: &ModelManager,
    model_id: &str,
) -> String {
    match model_manager.get_model_info(model_id) {
        Some(info) => crate::managers::model::effective_language(
            &settings.selected_language,
            &info.supported_languages,
            info.supports_language_detection,
        ),
        None => settings.selected_language.clone(),
    }
}

/// Resolve how confidently Handy knows the language of the text produced by a
/// transcription run. The UI language is deliberately not part of this
/// decision.
fn resolve_output_language_evidence(
    settings: &AppSettings,
    applied_language_hint: Option<&str>,
    supported_languages: &[String],
    translated_to_english: bool,
) -> OutputLanguageEvidence {
    if translated_to_english {
        return OutputLanguageEvidence::TranslatedToEnglish;
    }

    // Stored language intent is only evidence when this specific engine run
    // actually received the hint. Some multilingual engines (notably Parakeet
    // V3) always auto-detect and ignore Handy's selection; transcribe-cpp also
    // drops a requested hint when the loaded model does not advertise it.
    if let Some(language) = applied_language_hint.filter(|lang| !lang.is_empty() && *lang != "auto")
    {
        if settings.selected_language != "auto"
            && crate::managers::model::canonical_language_code(&settings.selected_language)
                == crate::managers::model::canonical_language_code(language)
        {
            return OutputLanguageEvidence::UserSelected(language.to_string());
        }

        // The engine may have required a concrete fallback even though the
        // user's persisted language was auto or unsupported.
        return OutputLanguageEvidence::ModelConstrained(language.to_string());
    }

    // A single-language model has a known output language without needing a
    // selectable language hint.
    if let [language] = supported_languages {
        return OutputLanguageEvidence::ModelConstrained(language.clone());
    }

    OutputLanguageEvidence::Unknown
}

/// Upgrade [`OutputLanguageEvidence::Unknown`] with the language the model
/// itself detected during the run (audio-based LID, e.g. Whisper in auto
/// mode). Stronger evidence resolved before the run is never overridden.
fn with_model_detected_language(
    evidence: OutputLanguageEvidence,
    detected: Option<String>,
) -> OutputLanguageEvidence {
    match (evidence, detected) {
        (OutputLanguageEvidence::Unknown, Some(language))
            if !language.is_empty() && language != "auto" =>
        {
            OutputLanguageEvidence::ModelDetected(language)
        }
        (evidence, _) => evidence,
    }
}

struct TranscribeCppRunPlan {
    task: Task,
    language: Option<String>,
    target_language: Option<String>,
}

/// Build the transcribe-cpp language/task options shared by batch and live
/// streaming paths.
fn transcribe_cpp_run_plan(
    translate_to_english: bool,
    effective_language: &str,
    model_languages: &[String],
    model_supports_translate: bool,
) -> TranscribeCppRunPlan {
    let requested_language = match effective_language {
        "auto" => None,
        other => Some(normalize_cjk_language(other).to_string()),
    };
    // Only pass a language the loaded model actually advertises (per
    // capabilities().languages); otherwise auto-detect rather than failing with
    // UNSUPPORTED_LANGUAGE. Language-agnostic models report an empty list, so
    // they always stay on auto.
    let language = requested_language.filter(|lang| model_languages.iter().any(|l| l == lang));
    let (task, target_language) = cpp_translation_task(
        translate_to_english,
        model_supports_translate,
        language.as_deref(),
    );

    TranscribeCppRunPlan {
        task,
        language,
        target_language,
    }
}

fn post_process_transcription_text(
    raw: String,
    settings: &AppSettings,
    custom_words_already_prompted: bool,
    output_language: &OutputLanguageEvidence,
    supported_languages: &[String],
) -> String {
    fail_open_text_transform(raw, |raw| {
        let corrected = if !settings.custom_words.is_empty() && !custom_words_already_prompted {
            apply_custom_words(
                &raw,
                &settings.custom_words,
                settings.word_correction_threshold,
            )
        } else {
            raw
        };

        // Last-resort language evidence: confidence-gated detection from the
        // transcribed text itself, constrained to the model's languages. Only
        // consulted when it can change the outcome (built-in gated fillers).
        let output_language = match output_language {
            OutputLanguageEvidence::Unknown
                if settings.filler_word_removal_enabled
                    && settings.custom_filler_words.is_none() =>
            {
                match detect_output_language(&corrected, supported_languages) {
                    Some(language) => {
                        debug!("Text-based language detection resolved '{}'", language);
                        OutputLanguageEvidence::TextDetected(language)
                    }
                    None => OutputLanguageEvidence::Unknown,
                }
            }
            other => other.clone(),
        };

        let without_fillers = remove_filler_words(
            &corrected,
            &output_language,
            &settings.custom_filler_words,
            settings.filler_word_removal_enabled,
        );

        normalize_transcription_output(&without_fillers)
    })
}

/// Optional text cleanup must never discard a successful model result. The
/// transform is pure and owns its input, so recovering the untouched text is
/// safe even if a bug in custom-word or filler filtering unwinds.
fn fail_open_text_transform<F>(raw: String, transform: F) -> String
where
    F: FnOnce(String) -> String,
{
    let fallback = raw.clone();
    match catch_unwind(AssertUnwindSafe(|| transform(raw))) {
        Ok(processed) => processed,
        Err(payload) => {
            error!(
                "Optional transcription text post-processing panicked: {}; using the raw transcription",
                panic_payload_message(payload.as_ref())
            );
            fallback
        }
    }
}

/// Decide a transcribe-cpp run's task + translation target from settings.
///
/// "Translate to English" only fires where the model advertises translation.
/// Unlike transcribe-rs (which forces the target to English itself when its
/// `translate` flag is set), transcribe-cpp requires an explicit
/// `target_language`: a null target defaults to the *source*, so a non-English
/// source silently becomes e.g. es→es and Canary rejects the unadvertised pair.
/// An English source is skipped entirely — en→en is not a real translation, and
/// it's reachable by default since auto-detect-less models coerce intent to "en".
///
/// Returns `(task, target_language)` ready to drop into `RunOptions`.
fn cpp_translation_task(
    translate_to_english: bool,
    model_supports_translate: bool,
    source_language: Option<&str>,
) -> (Task, Option<String>) {
    let translate_to_en =
        translate_to_english && model_supports_translate && source_language != Some("en");
    if translate_to_en {
        (Task::Translate, Some("en".to_string()))
    } else {
        (Task::Transcribe, None)
    }
}

/// Drain a stream command channel, ignoring fed audio, until the caller
/// finalizes or cancels. Used when streaming can't actually run (model not
/// loaded / not streaming-capable) so the finalize handshake still completes
/// and the caller falls back to batch transcription.
fn drain_until_finalize(rx: mpsc::Receiver<StreamCmd>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            StreamCmd::Feed(_) => {}
            StreamCmd::Finalize(reply) => {
                let _ = reply.send(None);
                break;
            }
            StreamCmd::Cancel => break,
        }
    }
}

/// Initialize the transcribe-cpp native backend once at startup: route native +
/// ggml diagnostics into the `log` facade and register compute backend modules.
/// In a static build (macOS Metal) `init_backends_default` is a harmless no-op;
/// in a `dynamic-backends` build it loads the per-ISA CPU / GPU modules. Must run
/// before the first model load.
pub fn init_transcribe_backend() {
    transcribe_cpp::init_logging();
    match transcribe_cpp::init_backends_default() {
        Ok(()) => {
            if transcribe_gpu_disabled_for_host() {
                warn!(
                    "Windows x64 build is running under emulation on an ARM64 host; \
                     disabling transcribe.cpp GPU acceleration and using CPU"
                );
            }
            let devices = transcribe_compute_devices();
            info!(
                "transcribe-cpp initialized with {} compute device(s): [{}]",
                devices.len(),
                devices
                    .iter()
                    .map(|d| format!("{} ({})", d.name, d.kind))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        Err(e) => warn!("Failed to initialize transcribe-cpp backends: {}", e),
    }
}

/// Human-readable list of the transcribe-cpp compute devices registered at
/// startup, for the `--list-devices` flag. The reported `index` is the
/// value to pass to `--device-index`. Backends must be initialized first
/// (see [`init_transcribe_backend`]).
pub fn describe_compute_devices() -> Vec<String> {
    transcribe_compute_devices()
        .into_iter()
        .map(|d| {
            let idx = d
                .index
                .map(|i| i.to_string())
                .unwrap_or_else(|| "-".to_string());
            let name = if d.description.is_empty() {
                d.name
            } else {
                d.description
            };
            let vram_mb = d.memory_total / (1024 * 1024);
            format!(
                "index={} kind={} name={} vram={}MB",
                idx, d.kind, name, vram_mb
            )
        })
        .collect()
}

/// Resolve a `--list-devices` registry index to an exact opaque device handle
/// for a transcribe-cpp model load (the `--device-index` flag). In 0.2 index 0
/// is an exact selection too; only an omitted index requests automatic device
/// selection. Errors if the index isn't a registered, loadable primary device.
fn resolve_device_index(index: usize) -> Result<(Backend, Option<transcribe_cpp::Device>)> {
    let device = transcribe_compute_devices()
        .into_iter()
        .find(|d| d.index == Some(index))
        .ok_or_else(|| {
            anyhow::anyhow!("No compute device with index {index} (see --list-devices)")
        })?;
    if matches!(
        device.device_type,
        transcribe_cpp::DeviceType::Accel | transcribe_cpp::DeviceType::Unknown
    ) {
        return Err(anyhow::anyhow!(
            "Device index {index} ({}) cannot host a model",
            device.kind
        ));
    }

    // 0.2's opaque handle makes every index, including zero, an exact
    // selection. Backend::Auto accepts any primary device and cannot conflict
    // with the selected device's vendor backend.
    Ok((Backend::Auto, Some(device)))
}

/// Map Handy's whisper accelerator setting to a transcribe-cpp [`Backend`].
///
/// `Auto` lets the library pick the best device (with CPU fallback), while
/// `Cpu` forces strict CPU. `Gpu` only remains as the companion setting for an
/// exact device; without a valid exact device it has the retired generic GPU
/// state's new Auto semantics. An emulated x64 process on Windows ARM64 forces
/// strict CPU for every setting.
fn select_transcribe_backend(setting: TranscribeAcceleratorSetting) -> Backend {
    select_transcribe_backend_for_host(setting, transcribe_gpu_disabled_for_host())
}

fn select_transcribe_backend_for_host(
    setting: TranscribeAcceleratorSetting,
    gpu_disabled: bool,
) -> Backend {
    match effective_transcribe_accelerator(setting, gpu_disabled) {
        TranscribeAcceleratorSetting::Cpu => Backend::Cpu,
        TranscribeAcceleratorSetting::Auto | TranscribeAcceleratorSetting::Gpu => Backend::Auto,
    }
}

/// Resolve the user's persisted GPU identity to a fresh opaque 0.2 device
/// handle. Registry indices and handles are process-local, so settings store a
/// key based on the backend's stable `device_id` (falling back to name for
/// backends such as Metal that do not report one).
fn resolve_gpu_device(
    setting: TranscribeAcceleratorSetting,
    gpu_device: Option<&str>,
) -> Option<transcribe_cpp::Device> {
    if transcribe_gpu_disabled_for_host() || setting != TranscribeAcceleratorSetting::Gpu {
        return None;
    }
    let gpu_device = gpu_device?;
    let resolved = transcribe_compute_devices().into_iter().find(|device| {
        is_transcribe_gpu_device(device) && transcribe_device_key(device) == gpu_device
    });
    if resolved.is_none() {
        warn!(
            "Stored transcribe GPU device '{}' is no longer available; using automatic device selection",
            gpu_device
        );
    }
    resolved
}

fn transcribe_device_key(device: &transcribe_cpp::Device) -> String {
    let (identity_kind, identity) = match device.device_id.as_deref() {
        Some(device_id) => ("id", device_id),
        None => ("name", device.name.as_str()),
    };
    serde_json::to_string(&(device.kind.as_str(), identity_kind, identity))
        .expect("transcribe device identity is always JSON serializable")
}

fn transcribe_device_label(device: &transcribe_cpp::Device) -> String {
    if device.description.is_empty() {
        device.name.clone()
    } else {
        device.description.clone()
    }
}

/// Apply the user's ORT accelerator preference to the transcribe-rs global.
/// Called on startup and before loading a model.
///
/// The transcribe.cpp (whisper-family) backend is no longer set here: it is
/// chosen at model-load time from [`select_transcribe_backend`], so changing the
/// accelerator only needs a model reload (see `reload_model_on_next_use`).
pub fn apply_accelerator_settings(app: &tauri::AppHandle) {
    use transcribe_rs::accel;

    let settings = get_settings(app);

    info!(
        "transcribe.cpp accelerator preference: {:?} (applied on next model load)",
        settings.transcribe_accelerator
    );

    let ort_pref = match settings.ort_accelerator {
        OrtAcceleratorSetting::Auto => accel::OrtAccelerator::Auto,
        OrtAcceleratorSetting::Cpu => accel::OrtAccelerator::CpuOnly,
        OrtAcceleratorSetting::Cuda => accel::OrtAccelerator::Cuda,
        OrtAcceleratorSetting::DirectMl => accel::OrtAccelerator::DirectMl,
        OrtAcceleratorSetting::Rocm => accel::OrtAccelerator::Rocm,
    };
    accel::set_ort_accelerator(ort_pref);
    info!("ORT accelerator set to: {}", ort_pref);
}

#[derive(Serialize, Clone, Debug, Type)]
pub struct GpuDeviceOption {
    pub id: String,
    pub name: String,
    pub total_vram_mb: usize,
}

static GPU_DEVICES: OnceLock<Vec<GpuDeviceOption>> = OnceLock::new();

fn transcribe_gpu_disabled_for_host() -> bool {
    crate::utils::is_windows_x64_emulated_on_arm64()
}

fn effective_transcribe_accelerator(
    setting: TranscribeAcceleratorSetting,
    gpu_disabled: bool,
) -> TranscribeAcceleratorSetting {
    if gpu_disabled {
        TranscribeAcceleratorSetting::Cpu
    } else {
        setting
    }
}

fn is_transcribe_gpu_device(device: &transcribe_cpp::Device) -> bool {
    matches!(
        device.device_type,
        transcribe_cpp::DeviceType::Gpu | transcribe_cpp::DeviceType::Igpu
    )
}

fn transcribe_device_allowed(kind: &str, gpu_disabled: bool) -> bool {
    !gpu_disabled || matches!(kind, "cpu" | "accel")
}

fn transcribe_compute_devices() -> Vec<transcribe_cpp::Device> {
    let devices = transcribe_cpp::devices();
    let gpu_disabled = transcribe_gpu_disabled_for_host();
    if !gpu_disabled {
        return devices;
    }

    devices
        .into_iter()
        .filter(|device| transcribe_device_allowed(&device.kind, gpu_disabled))
        .collect()
}

fn available_transcribe_accelerators(gpu_disabled: bool) -> Vec<String> {
    if gpu_disabled {
        vec!["cpu".to_string()]
    } else {
        vec!["auto".to_string(), "cpu".to_string(), "gpu".to_string()]
    }
}

fn cached_gpu_devices() -> &'static [GpuDeviceOption] {
    // GPU compute devices transcribe-cpp registered at startup. `id` is a
    // persistent identity key, never the process-local registry index. It uses
    // the backend's device_id where available and its name otherwise (Metal).
    // `total_vram_mb` is 0 when the backend does not report capacity.
    GPU_DEVICES.get_or_init(|| {
        transcribe_compute_devices()
            .into_iter()
            .filter(is_transcribe_gpu_device)
            .map(|d| GpuDeviceOption {
                id: transcribe_device_key(&d),
                name: transcribe_device_label(&d),
                total_vram_mb: (d.memory_total / (1024 * 1024)) as usize,
            })
            .collect()
    })
}

#[derive(Serialize, Clone, Debug, Type)]
pub struct AvailableAccelerators {
    pub transcribe: Vec<String>,
    pub ort: Vec<String>,
    pub gpu_devices: Vec<GpuDeviceOption>,
}

/// Return the accelerators available to this process on its current host.
pub fn get_available_accelerators() -> AvailableAccelerators {
    use transcribe_rs::accel::OrtAccelerator;

    let ort_options: Vec<String> = OrtAccelerator::available()
        .into_iter()
        .map(|a| a.to_string())
        .collect();

    let transcribe_options = available_transcribe_accelerators(transcribe_gpu_disabled_for_host());

    AvailableAccelerators {
        transcribe: transcribe_options,
        ort: ort_options,
        gpu_devices: cached_gpu_devices().to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managers::model::{ModelInfo, ModelSource};

    fn languages(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|code| (*code).to_string()).collect()
    }

    #[test]
    fn feed_watch_reports_each_stall_once_and_how_long_it_lasted() {
        let mut watch = FeedWatch::new();
        assert!(!watch.is_stalled());
        assert!(watch.fed().is_none(), "audio without a stall ends nothing");

        assert!(watch.timed_out(), "the first timeout starts the stall");
        assert!(watch.is_stalled());
        assert!(
            !watch.timed_out(),
            "later timeouts belong to the same stall"
        );

        assert!(watch.fed().is_some(), "audio ends the stall");
        assert!(!watch.is_stalled());
        assert!(watch.fed().is_none(), "a stall ends only once");

        assert!(watch.timed_out(), "a new stall is reported again");
    }

    #[test]
    fn normal_hosts_preserve_every_transcribe_accelerator_setting() {
        for setting in [
            TranscribeAcceleratorSetting::Auto,
            TranscribeAcceleratorSetting::Cpu,
            TranscribeAcceleratorSetting::Gpu,
        ] {
            assert_eq!(effective_transcribe_accelerator(setting, false), setting);
        }
        assert_eq!(
            available_transcribe_accelerators(false),
            ["auto", "cpu", "gpu"]
        );
        assert_eq!(
            select_transcribe_backend_for_host(TranscribeAcceleratorSetting::Auto, false),
            Backend::Auto
        );
        assert_eq!(
            select_transcribe_backend_for_host(TranscribeAcceleratorSetting::Cpu, false),
            Backend::Cpu
        );
        assert_eq!(
            select_transcribe_backend_for_host(TranscribeAcceleratorSetting::Gpu, false),
            Backend::Auto
        );
        for kind in ["cpu", "accel", "metal", "cuda", "vulkan", "gpu"] {
            assert!(transcribe_device_allowed(kind, false));
        }
    }

    #[test]
    fn emulated_x64_on_arm64_forces_every_transcribe_setting_to_cpu() {
        for setting in [
            TranscribeAcceleratorSetting::Auto,
            TranscribeAcceleratorSetting::Cpu,
            TranscribeAcceleratorSetting::Gpu,
        ] {
            assert_eq!(
                effective_transcribe_accelerator(setting, true),
                TranscribeAcceleratorSetting::Cpu
            );
            assert_eq!(
                select_transcribe_backend_for_host(setting, true),
                Backend::Cpu
            );
        }
        assert_eq!(available_transcribe_accelerators(true), ["cpu"]);
        assert!(transcribe_device_allowed("cpu", true));
        assert!(transcribe_device_allowed("accel", true));
        for kind in ["metal", "cuda", "vulkan", "gpu", "unknown"] {
            assert!(!transcribe_device_allowed(kind, true));
        }
    }

    #[test]
    fn optional_text_transform_falls_back_to_raw_text_after_panic() {
        let raw = "原始轉錄。".to_string();
        let result = fail_open_text_transform(raw.clone(), |_| {
            panic!("simulated optional cleanup failure")
        });

        assert_eq!(result, raw);
    }

    #[test]
    fn portuguese_transcription_does_not_use_english_ui_filler_words() {
        let settings = AppSettings {
            app_language: "en".to_string(),
            selected_language: "pt-BR".to_string(),
            ..Default::default()
        };
        let supported = languages(&["en", "pt"]);
        let evidence = resolve_output_language_evidence(&settings, Some("pt"), &supported, false);

        let result = post_process_transcription_text(
            "eu vi um carro".to_string(),
            &settings,
            false,
            &evidence,
            &supported,
        );

        assert_eq!(
            evidence,
            OutputLanguageEvidence::UserSelected("pt".to_string())
        );
        assert_eq!(result, "eu vi um carro");
    }

    #[test]
    fn norwegian_alias_is_recorded_as_user_selected_evidence() {
        let settings = AppSettings {
            selected_language: "no".to_string(),
            ..Default::default()
        };

        let evidence =
            resolve_output_language_evidence(&settings, Some("nb"), &languages(&["nb"]), false);

        assert_eq!(
            evidence,
            OutputLanguageEvidence::UserSelected("nb".to_string())
        );
    }

    #[test]
    fn auto_language_without_detection_skips_gated_filler_removal() {
        let settings = AppSettings {
            selected_language: "auto".to_string(),
            ..Default::default()
        };
        let evidence =
            resolve_output_language_evidence(&settings, None, &languages(&["en", "pt"]), false);

        // Too short for a reliable text detection, so the gated "um" must
        // survive; the universal "uhm" is removed regardless.
        let result = post_process_transcription_text(
            "um uhm ok".to_string(),
            &settings,
            false,
            &evidence,
            &languages(&["en", "pt"]),
        );

        assert_eq!(evidence, OutputLanguageEvidence::Unknown);
        assert_eq!(result, "um ok");
    }

    #[test]
    fn unknown_evidence_with_confident_text_detection_removes_gated_fillers() {
        let settings = AppSettings {
            selected_language: "auto".to_string(),
            ..Default::default()
        };

        let result = post_process_transcription_text(
            "um so the weather forecast said it would probably rain throughout the whole weekend"
                .to_string(),
            &settings,
            false,
            &OutputLanguageEvidence::Unknown,
            &languages(&["en", "pt", "es", "de"]),
        );

        assert_eq!(
            result,
            "so the weather forecast said it would probably rain throughout the whole weekend"
        );
    }

    #[test]
    fn unknown_evidence_with_portuguese_text_preserves_um() {
        let settings = AppSettings {
            selected_language: "auto".to_string(),
            ..Default::default()
        };

        let result = post_process_transcription_text(
            "eu vi um carro na rua ontem de manhã quando fui ao mercado".to_string(),
            &settings,
            false,
            &OutputLanguageEvidence::Unknown,
            &languages(&["en", "pt", "es", "de"]),
        );

        assert_eq!(
            result,
            "eu vi um carro na rua ontem de manhã quando fui ao mercado"
        );
    }

    #[test]
    fn model_detected_language_upgrades_unknown_evidence_only() {
        assert_eq!(
            with_model_detected_language(OutputLanguageEvidence::Unknown, Some("en".to_string())),
            OutputLanguageEvidence::ModelDetected("en".to_string())
        );
        assert_eq!(
            with_model_detected_language(OutputLanguageEvidence::Unknown, Some("auto".to_string())),
            OutputLanguageEvidence::Unknown
        );
        assert_eq!(
            with_model_detected_language(OutputLanguageEvidence::Unknown, None),
            OutputLanguageEvidence::Unknown
        );
        assert_eq!(
            with_model_detected_language(
                OutputLanguageEvidence::UserSelected("pt".to_string()),
                Some("en".to_string())
            ),
            OutputLanguageEvidence::UserSelected("pt".to_string())
        );
    }

    #[test]
    fn auto_language_uses_single_language_model_as_evidence() {
        let settings = AppSettings {
            selected_language: "auto".to_string(),
            ..Default::default()
        };

        let evidence =
            resolve_output_language_evidence(&settings, None, &languages(&["en"]), false);

        assert_eq!(
            evidence,
            OutputLanguageEvidence::ModelConstrained("en".to_string())
        );
    }

    #[test]
    fn unsupported_explicit_language_uses_model_fallback_as_evidence() {
        let settings = AppSettings {
            selected_language: "pt".to_string(),
            ..Default::default()
        };

        let evidence = resolve_output_language_evidence(
            &settings,
            Some("en"),
            &languages(&["en", "de"]),
            false,
        );

        assert_eq!(
            evidence,
            OutputLanguageEvidence::ModelConstrained("en".to_string())
        );
    }

    #[test]
    fn ignored_user_language_is_not_output_evidence() {
        let settings = AppSettings {
            // Parakeet V3 ignores language hints and auto-detects even when a
            // selection from the previously active model remains persisted.
            selected_language: "en".to_string(),
            ..Default::default()
        };
        let supported = languages(&["en", "de", "pt"]);

        let evidence = resolve_output_language_evidence(&settings, None, &supported, false);
        assert_eq!(evidence, OutputLanguageEvidence::Unknown);

        let result = post_process_transcription_text(
            "eu vi um carro".to_string(),
            &settings,
            false,
            &evidence,
            &supported,
        );
        assert_eq!(result, "eu vi um carro");
    }

    #[test]
    fn unapplied_transcribe_cpp_language_is_not_output_evidence() {
        let settings = AppSettings {
            selected_language: "en".to_string(),
            ..Default::default()
        };
        let supported = languages(&[]);
        let plan = transcribe_cpp_run_plan(false, "en", &supported, false);

        assert_eq!(plan.language, None);
        assert_eq!(
            resolve_output_language_evidence(
                &settings,
                plan.language.as_deref(),
                &supported,
                false,
            ),
            OutputLanguageEvidence::Unknown
        );
    }

    #[test]
    fn translated_output_is_treated_as_english() {
        let settings = AppSettings {
            selected_language: "pt".to_string(),
            ..Default::default()
        };

        let evidence = resolve_output_language_evidence(
            &settings,
            Some("pt"),
            &languages(&["en", "pt"]),
            true,
        );

        assert_eq!(evidence, OutputLanguageEvidence::TranslatedToEnglish);
    }

    #[test]
    fn transcribe_cpp_run_plan_maps_chinese_variants() {
        let plan = transcribe_cpp_run_plan(false, "zh-Hant", &languages(&["zh"]), true);

        assert!(matches!(plan.task, Task::Transcribe));
        assert_eq!(plan.language.as_deref(), Some("zh"));
        assert_eq!(plan.target_language, None);
    }

    #[test]
    fn transcribe_cpp_run_plan_skips_english_translation() {
        let plan = transcribe_cpp_run_plan(true, "en", &languages(&["en", "es"]), true);

        assert!(matches!(plan.task, Task::Transcribe));
        assert_eq!(plan.language.as_deref(), Some("en"));
        assert_eq!(plan.target_language, None);
    }

    #[test]
    fn transcribe_cpp_run_plan_translates_supported_non_english() {
        let plan = transcribe_cpp_run_plan(true, "es", &languages(&["en", "es"]), true);

        assert!(matches!(plan.task, Task::Translate));
        assert_eq!(plan.language.as_deref(), Some("es"));
        assert_eq!(plan.target_language.as_deref(), Some("en"));
    }

    #[test]
    fn transcribe_cpp_run_plan_requires_model_translation_support() {
        let plan = transcribe_cpp_run_plan(true, "es", &languages(&["en", "es"]), false);

        assert!(matches!(plan.task, Task::Transcribe));
        assert_eq!(plan.language.as_deref(), Some("es"));
        assert_eq!(plan.target_language, None);
    }

    fn model_info(id: &str, engine_type: EngineType, is_downloaded: bool) -> ModelInfo {
        ModelInfo {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            filename: String::new(),
            source: ModelSource::Local,
            size_mb: 0,
            is_downloaded,
            is_downloading: false,
            partial_size: 0,
            is_directory: false,
            engine_type,
            accuracy_score: 0.0,
            speed_score: 0.0,
            supports_translation: false,
            is_recommended: false,
            supported_languages: Vec::new(),
            supports_language_selection: false,
            is_custom: false,
            supports_streaming: false,
            supports_language_detection: false,
        }
    }

    #[test]
    fn ensure_model_loaded_returns_immediately_when_ready() {
        // Fast path: model loaded + no reload pending -> no load attempt.
        let attempts = Arc::new(AtomicU64::new(0));
        let result = ensure_model_loaded_with(
            &Arc::new(Mutex::new(false)),
            &Arc::new(Condvar::new()),
            &AtomicBool::new(false),
            || true,
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn ensure_model_loaded_waits_for_in_flight_load() {
        // Wait path: a concurrent load holds the flag; ensure() must block
        // until it clears, then take the fast path without loading again.
        let is_loading = Arc::new(Mutex::new(true));
        let condvar = Arc::new(Condvar::new());
        let is_loaded = Arc::new(AtomicBool::new(false));
        let waiter = {
            let is_loading = Arc::clone(&is_loading);
            let condvar = Arc::clone(&condvar);
            let is_loaded = Arc::clone(&is_loaded);
            thread::spawn(move || {
                // Simulate the in-flight load finishing.
                thread::sleep(Duration::from_millis(50));
                is_loaded.store(true, Ordering::SeqCst);
                let mut loading = is_loading.lock().unwrap();
                *loading = false;
                condvar.notify_all();
            })
        };
        let result = ensure_model_loaded_with(
            &is_loading,
            &condvar,
            &AtomicBool::new(false),
            || is_loaded.load(Ordering::SeqCst),
            || panic!("must not attempt a second load"),
        );
        waiter.join().unwrap();
        assert!(result.is_ok());
    }

    #[test]
    fn ensure_model_loaded_propagates_failed_load() {
        // Failed-load path: nothing loaded and the attempt errors -> the
        // underlying error surfaces to the caller instead of being swallowed.
        let result = ensure_model_loaded_with(
            &Arc::new(Mutex::new(false)),
            &Arc::new(Condvar::new()),
            &AtomicBool::new(false),
            || false,
            || Err(anyhow::anyhow!("boom")),
        );
        assert_eq!(result.unwrap_err().to_string(), "boom");
    }

    #[test]
    fn ensure_model_loaded_reloads_when_reload_pending() {
        // Reload-pending path: the model reports loaded but the stale-engine
        // flag is set -> one synchronous load runs and consumes the flag.
        let reload_pending = AtomicBool::new(true);
        let attempts = Arc::new(AtomicU64::new(0));
        let attempt_counter = Arc::clone(&attempts);
        let result = ensure_model_loaded_with(
            &Arc::new(Mutex::new(false)),
            &Arc::new(Condvar::new()),
            &reload_pending,
            || true,
            || {
                attempt_counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        );
        assert!(result.is_ok());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(!reload_pending.load(Ordering::SeqCst));
    }

    #[test]
    fn fallback_prefers_downloaded_same_engine_type() {
        let models = vec![
            model_info("parakeet-missing", EngineType::Parakeet, false),
            model_info("parakeet", EngineType::Parakeet, true),
            model_info("whisper", EngineType::TranscribeCpp, true),
        ];
        let picked = select_fallback_model(&models, Some(EngineType::Parakeet));
        assert_eq!(picked.as_deref(), Some("parakeet"));
    }

    #[test]
    fn fallback_crosses_engine_types_or_handles_unknown_selection() {
        let models = vec![
            model_info("moonshine-missing", EngineType::Moonshine, false),
            model_info("sensevoice", EngineType::SenseVoice, true),
        ];
        // No downloaded Parakeet -> any downloaded model is accepted.
        let crossed = select_fallback_model(&models, Some(EngineType::Parakeet));
        assert_eq!(crossed.as_deref(), Some("sensevoice"));
        // Unknown selected id -> no engine type known, still finds a model.
        let unknown = select_fallback_model(&models, None);
        assert_eq!(unknown.as_deref(), Some("sensevoice"));
    }

    #[test]
    fn fallback_returns_none_when_nothing_downloaded() {
        let models = vec![
            model_info("sensevoice", EngineType::SenseVoice, false),
            model_info("parakeet", EngineType::Parakeet, false),
        ];
        let picked = select_fallback_model(&models, Some(EngineType::SenseVoice));
        assert_eq!(picked, None);
    }
}

impl Drop for TranscriptionManager {
    fn drop(&mut self) {
        // Skip shutdown unless this is the very last clone. TranscriptionManager
        // is cloned by initiate_model_load() and the watcher thread — those
        // clones dropping must not kill the watcher. The watcher thread holds
        // its own clone, so engine's strong_count is always >= 2 while the
        // watcher is alive. When it reaches 1, only this instance remains
        // and we can safely shut down.
        if Arc::strong_count(&self.engine) > 1 {
            return;
        }

        // Signal the watcher thread to shutdown
        self.shutdown_signal.store(true, Ordering::Relaxed);

        // Wait for the thread to finish gracefully.
        // Use match instead of unwrap to avoid panicking if the mutex is
        // poisoned — a panic inside Drop calls abort().
        let mut guard = match self.watcher_handle.lock() {
            Ok(g) => g,
            Err(e) => {
                warn!("Recovered poisoned watcher_handle mutex during TranscriptionManager drop — a panic occurred earlier this session");
                e.into_inner()
            }
        };
        if let Some(handle) = guard.take() {
            if let Err(e) = handle.join() {
                warn!("Failed to join idle watcher thread: {:?}", e);
            } else {
                debug!("Idle watcher thread joined successfully");
            }
        }
    }
}
