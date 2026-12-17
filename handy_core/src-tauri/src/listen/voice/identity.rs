// Speaker identity engine (design D4/D8, tasks 4.2).
//
// Split in two layers, mirroring `side_tap.rs`:
//   * `IdentityCore` — pure, synchronous logic: pick the line's side from the
//     per-side voiced shares, embed its voiced windows, and debounce probes.
//   * `SpeakerIdentity` — the thread wrapper: owns the core on a dedicated
//     inference thread so embedding never blocks the audio pump, ASR or
//     storage. Lines are submitted and answered asynchronously: the caller
//     waits at most `LINE_TIMEOUT` for a label and picks up late results via
//     `drain_backfills` (the row lands untagged first and is backfilled).
//     Under backlog the engine sheds live probes first, then lines.
//
// Any embedding failure degrades that one line to UIA fallback; transcript
// text is never affected.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) use super::window::{LinePiece, WindowThresholds};
use super::window::WindowClusterer;
use super::embedding::EmbeddingModel;
use super::fbank::{subtract_global_mean, Fbank};
use crate::listen::side_tap::{Side, VoicedSamples};
use crate::listen::speaker::FAR_END_SHARE;

const SAMPLE_RATE: u64 = 16_000;
/// Minimum voiced share on the dominant side to attribute a line.
const SIDE_EVIDENCE_MIN: f64 = 0.2;
/// Window within which a too-short line inherits the neighbour's cluster.
const SHORT_INHERIT_WINDOW_MS: u64 = 2000;
/// Unlabeled short lines ending more than this before a new line's start are dropped.
const UNLABELED_RETENTION_MS: u64 = 10_000;
/// Most unlabeled short lines kept per side; the earliest-ending one is evicted first.
const MAX_UNLABELED_PER_SIDE: usize = 8;
/// Line-embedding timeout: the caller stops waiting and backfills later.
pub(crate) const LINE_TIMEOUT: Duration = Duration::from_millis(400);
/// Consecutive consistent probes required before the live label switches.
const PROBE_STABLE_RUNS: u32 = 2;

const NEAR_SOFT_CAP: usize = 4;

/// Extracts a speaker embedding from working-rate (16 kHz) samples. A trait
/// keeps the engine testable without the ONNX model.
pub(crate) trait Embedder: Send {
    fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>, String>;
}

/// Production embedder: fbank + global-mean + the bundled CAM++ model.
pub(crate) struct CampplusEmbedder {
    fbank: Fbank,
    model: EmbeddingModel,
}

impl CampplusEmbedder {
    /// Load the model and run the design D9 self-check; an Err disables the
    /// feature (behaviour equals `off`).
    pub(crate) fn load(model_path: &Path) -> Result<Self, String> {
        let mut model = EmbeddingModel::load(model_path).map_err(|e| e.to_string())?;
        model.self_check()?;
        Ok(Self {
            fbank: Fbank::new(),
            model,
        })
    }
}

impl Embedder for CampplusEmbedder {
    fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>, String> {
        let mut frames = self.fbank.compute(samples);
        if frames.is_empty() {
            return Err("no fbank frames".into());
        }
        subtract_global_mean(&mut frames);
        self.model.embed(&frames).map_err(|e| e.to_string())
    }
}

/// Per-meeting engine configuration.
#[derive(Clone, Copy)]
pub(crate) struct IdentityConfig {
    pub far_soft_cap: usize,
    pub cluster: WindowThresholds,
    /// Strong voiced share used for overlap detection and the echo guard.
    pub side_share_min: f64,
    /// Line backlog age past which new lines are shed (spec: 5 s).
    pub backlog_limit: Duration,
    /// Probe backlog age past which probes are shed first (2 probe
    /// intervals, i.e. the live label has already missed a couple of ticks).
    pub probe_shed_after: Duration,
}

impl IdentityConfig {
    pub(crate) fn new(far_soft_cap: usize) -> Self {
        Self {
            far_soft_cap,
            cluster: WindowThresholds::default(),
            side_share_min: FAR_END_SHARE,
            backlog_limit: Duration::from_secs(5),
            probe_shed_after: Duration::from_secs(1),
        }
    }
}

/// One committed line to attribute. Samples are sliced by the caller from the
/// `SideTap` ring (only the ranges that are voiced); the engine picks the side
/// from the shares and embeds it.
pub(crate) struct LineRequest {
    pub start_ms: u64,
    pub end_ms: u64,
    pub near_share: Option<f64>,
    pub far_share: Option<f64>,
    pub near_samples: VoicedSamples,
    pub far_samples: VoicedSamples,
}

/// Attribution of one line: its side, cluster key, display index, confidence
/// (cosine to the assigned centroid) and whether both sides were voiced.
#[derive(Clone)]
pub(crate) struct LineLabel {
    pub side: Side,
    pub cluster_key: String,
    pub display_index: usize,
    pub confidence: f32,
    pub is_overlapping: bool,
    pub pieces: Vec<LinePiece>,
}

pub(crate) fn dominant_piece(pieces: &[LinePiece]) -> Option<&LinePiece> {
    // In a duration tie the earlier piece supplies the compatibility fields.
    pieces.iter().rev().max_by_key(|p| p.end_ms - p.start_ms)
}

impl LineLabel {
    fn from_pieces(side: Side, side_overlap: bool, pieces: Vec<LinePiece>) -> Option<Self> {
        let dominant = dominant_piece(&pieces)?;
        Some(Self {
            side, cluster_key: dominant.cluster_key.clone(),
            display_index: dominant.display_index, confidence: dominant.confidence,
            is_overlapping: side_overlap || pieces.len() > 1, pieces,
        })
    }
}

/// Window memberships are retained through stop so retroactive candidate
/// assignments and merged keys can be read on the original ASR timeline.
pub(crate) struct Diarization {
    clusters: [WindowClusterer; 2],
    lines: [BTreeMap<(u64, u64), (bool, LineEvidence)>; 2],
}

enum LineEvidence {
    Windows(Vec<usize>),
    Neighbour(LinePiece),
}

impl Diarization {
    pub(crate) fn line(&self, side: Side, start: u64, end: u64) -> Option<LineLabel> {
        let (overlap, evidence) = self.lines[side_index(side)].get(&(start, end))?;
        let clusters = self.side(side);
        let pieces = match evidence {
            LineEvidence::Windows(windows) => clusters.pieces(windows, start, end),
            LineEvidence::Neighbour(piece) => vec![LinePiece {
                cluster_key: clusters.resolve_key(&piece.cluster_key)?,
                display_index: clusters.display_index(&piece.cluster_key)?,
                ..piece.clone()
            }],
        };
        LineLabel::from_pieces(side, *overlap, pieces)
    }

    pub(crate) fn side(&self, side: Side) -> &WindowClusterer {
        &self.clusters[side_index(side)]
    }

    /// A resolved cluster's voiceprint on this side (design D9); the same key
    /// the `meeting_speakers` rows use, redirecting through any merge.
    pub(crate) fn centroid(&self, side: Side, key: &str) -> Option<Vec<f32>> {
        self.side(side).centroid(key)
    }

    /// Every surviving cluster's key and voiceprint on this side (design D9),
    /// written once at stop to persist the meeting's voiceprints.
    pub(crate) fn centroids(&self, side: Side) -> Vec<(String, Vec<f32>)> {
        self.side(side).centroids()
    }
}

pub(crate) fn log_shadow_line(start: u64, end: u64, label: Option<&LineLabel>, uia: Option<&str>) {
    if log::log_enabled!(log::Level::Debug) {
        let pieces = label.map(|l| l.pieces.iter().map(|p| {
            format!("{:?}/{}/{}-{}/{:.3}", l.side, p.cluster_key, p.start_ms, p.end_ms, p.confidence)
        }).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        log::debug!("speaker identity: {start}-{end} ms pieces=[{pieces}] uia={uia:?}");
    }
}

/// One live probe: the active side and its most recent window of samples.
pub(crate) struct ProbeRequest {
    pub side: Side,
    pub samples: Vec<f32>,
}

/// Debounced live label for a side (design D8).
#[derive(Clone)]
pub(crate) struct ProbeLabel {
    pub cluster_key: Option<String>,
    pub display_index: Option<usize>,
}

fn side_index(side: Side) -> usize {
    match side {
        Side::Near => 0,
        Side::Far => 1,
    }
}

pub(crate) fn dominant_side(near: f64, far: f64) -> Option<Side> {
    if near.max(far) < SIDE_EVIDENCE_MIN {
        return None;
    }
    Some(if near > far { Side::Near } else { Side::Far })
}

/// Set carried over to a short line from its most recent labelled neighbour
/// on the same side (spec: 不足 1.5 秒时沿用同侧 2 秒内相邻行的簇).
struct Inherit {
    end_ms: u64,
    cluster_key: String,
    confidence: f32,
}

/// A short line that got a side but no label; a later same-side line with its own
/// embedding can adopt it (`IdentityCore::adopt_short_lines`).
struct Unlabeled {
    start_ms: u64,
    end_ms: u64,
}

/// A short line attributed by a later same-side line with its own embedding.
pub(crate) struct Adoption {
    pub(crate) start_ms: u64,
    pub(crate) end_ms: u64,
    pub(crate) label: LineLabel,
}

/// Live-probe debounce state for one side.
#[derive(Default)]
struct Debounce {
    last_key: Option<String>,
    runs: u32,
    stable: Option<ProbeLabel>,
}

/// Pure engine logic: no threads, no blocking. Holds both sides' clusterers,
/// the embedder and the probe debounce.
struct IdentityCore {
    embedder: Box<dyn Embedder>,
    diarization: Diarization,
    side_share_min: f64,
    last_label: [Option<Inherit>; 2],
    /// Sorted by end time so the closest preceding lines are visited first.
    unlabeled: [Vec<Unlabeled>; 2],
    adoptions: Vec<Adoption>,
    debounce: [Debounce; 2],
}

impl IdentityCore {
    fn new(config: IdentityConfig, embedder: Box<dyn Embedder>) -> Self {
        Self {
            diarization: Diarization {
                clusters: [
                    WindowClusterer::new(NEAR_SOFT_CAP, config.cluster),
                    WindowClusterer::new(config.far_soft_cap, config.cluster),
                ],
                lines: [BTreeMap::new(), BTreeMap::new()],
            },
            embedder,
            side_share_min: config.side_share_min,
            last_label: [None, None],
            unlabeled: [Vec::new(), Vec::new()],
            adoptions: Vec::new(),
            debounce: [Debounce::default(), Debounce::default()],
        }
    }

    /// Pick the dominant side (far on ties) and flag two strong sides.
    fn pick_side(&self, req: &LineRequest) -> Option<(Side, bool)> {
        let near = req.near_share.unwrap_or(0.0);
        let far = req.far_share.unwrap_or(0.0);
        let side = dominant_side(near, far)?;
        let overlap = near >= self.side_share_min && far >= self.side_share_min;
        Some((side, overlap))
    }

    fn label_line(&mut self, req: &LineRequest) -> Option<LineLabel> {
        if req.end_ms <= req.start_ms {
            return None;
        }
        let cutoff = req.start_ms.saturating_sub(UNLABELED_RETENTION_MS);
        for lines in &mut self.unlabeled {
            lines.retain(|line| line.end_ms >= cutoff);
        }
        let (side, side_overlap) = self.pick_side(req)?;
        let i = side_index(side);

        // Echo protection (spec 行级声纹嵌入): while the far side is voiced
        // the mic may only be hearing the speaker output, so no near
        // embedding is taken; that line falls back to UIA.
        if side == Side::Near && req.far_share.is_some_and(|s| s >= self.side_share_min) {
            return None;
        }

        let samples = match side {
            Side::Near => &req.near_samples,
            Side::Far => &req.far_samples,
        };
        let voiced_ms = samples.pcm.len() as u64 * 1000 / SAMPLE_RATE;
        let clusters = &mut self.diarization.clusters[i];

        // Too short for a trustworthy embedding: inherit the neighbour's
        // cluster when there is a recent one, else no audio label.
        if voiced_ms < clusters.thresholds.min_voiced_window_ms {
            let Some(inherit) = self.last_label[i]
                .as_ref()
                .filter(|last| req.start_ms.saturating_sub(last.end_ms) <= SHORT_INHERIT_WINDOW_MS)
            else {
                let lines = &mut self.unlabeled[i];
                let pos = lines.partition_point(|line| line.end_ms <= req.end_ms);
                lines.insert(
                    pos,
                    Unlabeled {
                        start_ms: req.start_ms,
                        end_ms: req.end_ms,
                    },
                );
                if lines.len() > MAX_UNLABELED_PER_SIDE {
                    lines.remove(0);
                }
                return None;
            };
            let key = clusters.resolve_key(&inherit.cluster_key)?;
            let piece = LinePiece {
                start_ms: req.start_ms, end_ms: req.end_ms,
                display_index: clusters.display_index(&key)?,
                cluster_key: key, confidence: inherit.confidence,
            };
            self.diarization.lines[i].insert((req.start_ms, req.end_ms),
                (side_overlap, LineEvidence::Neighbour(piece.clone())));
            return LineLabel::from_pieces(side, side_overlap, vec![piece]);
        }

        let windows = match clusters.observe(samples, self.embedder.as_mut()) {
            Ok(windows) => windows,
            Err(e) => {
                log::warn!("speaker window embedding failed (side {side:?}): {e}");
                return None;
            }
        };
        self.diarization.lines[i].insert((req.start_ms, req.end_ms),
            (side_overlap, LineEvidence::Windows(windows)));
        let label = self.diarization.line(side, req.start_ms, req.end_ms)?;
        let last = label.pieces.last()?;
        self.last_label[i] = Some(Inherit {
            end_ms: req.end_ms, cluster_key: last.cluster_key.clone(), confidence: last.confidence,
        });
        self.adopt_short_lines(req.start_ms, &label);
        Some(label)
    }

    fn adopt_short_lines(&mut self, mut start_ms: u64, label: &LineLabel) {
        let lines = &mut self.unlabeled[side_index(label.side)];
        while let Some(line) = lines.last() {
            if start_ms.saturating_sub(line.end_ms) > SHORT_INHERIT_WINDOW_MS {
                break;
            }
            let piece = LinePiece {
                start_ms: line.start_ms, end_ms: line.end_ms, ..label.pieces[0].clone()
            };
            self.diarization.lines[side_index(label.side)].insert((line.start_ms, line.end_ms),
                (false, LineEvidence::Neighbour(piece.clone())));
            self.adoptions.push(Adoption {
                start_ms: line.start_ms,
                end_ms: line.end_ms,
                label: LineLabel::from_pieces(label.side, false, vec![piece]).expect("one piece"),
            });
            start_ms = line.start_ms;
            lines.pop();
        }
    }

    /// Probe the active side without updating any centroid; the label only
    /// switches after `PROBE_STABLE_RUNS` consecutive consistent probes.
    /// Returns the current stable label (possibly still None just after a
    /// switch begins).
    fn probe_live(&mut self, req: &ProbeRequest) -> Option<ProbeLabel> {
        let i = side_index(req.side);
        if req.samples.is_empty() {
            return self.debounce[i].stable.clone();
        }
        let key = match self.embedder.embed(&req.samples) {
            Ok(e) => self.diarization.side(req.side).nearest(&e).map(|(k, _)| k),
            Err(e) => {
                log::warn!("live probe embedding failed (side {:?}): {e}", req.side);
                return self.debounce[i].stable.clone();
            }
        };
        let d = &mut self.debounce[i];
        if key.is_some() && key == d.last_key {
            d.runs += 1;
        } else {
            d.last_key = key.clone();
            d.runs = 1;
        }
        if d.runs >= PROBE_STABLE_RUNS {
            d.stable = Some(ProbeLabel {
                display_index: key
                    .as_deref()
                    .and_then(|k| self.diarization.side(req.side).display_index(k)),
                cluster_key: key,
            });
        }
        d.stable.clone()
    }

    fn finish(&mut self) {
        for c in &mut self.diarization.clusters {
            c.merge_pass();
        }
    }
}

/// A submitted line awaiting its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineTicket {
    id: u64,
    pub span: (u64, u64),
}

enum LineLog {
    Silent,
    Shadow(Option<String>),
}

enum Job {
    Line { req: LineRequest, reply: SyncSender<LineLabel>, log: LineLog },
    Probe { req: ProbeRequest },
    Centroid { side: Side, key: String, reply: SyncSender<Option<Vec<f32>>> },
    Finish,
}

/// Outstanding-work accounting for backlog shedding.
struct Backlog {
    inflight: usize,
    oldest: Option<Instant>,
}

impl Backlog {
    fn submit(&mut self) {
        if self.inflight == 0 {
            self.oldest = Some(Instant::now());
        }
        self.inflight += 1;
    }

    fn complete(&mut self) {
        self.inflight = self.inflight.saturating_sub(1);
        if self.inflight == 0 {
            self.oldest = None;
        }
    }

    fn age(&self) -> Option<Duration> {
        self.oldest.map(|t| t.elapsed())
    }
}

/// Thread-safe handle over the identity engine. Public methods are
/// non-blocking except `wait_label`.
pub(crate) struct SpeakerIdentity {
    tx: SyncSender<Job>,
    worker: Mutex<Option<JoinHandle<Diarization>>>,
    pending: Arc<Mutex<Vec<(LineTicket, Receiver<LineLabel>)>>>,
    adoptions: Arc<Mutex<Vec<Adoption>>>,
    rewrites: Arc<Mutex<Vec<(String, String, usize)>>>,
    live: Arc<Mutex<[Option<ProbeLabel>; 2]>>,
    backlog: Arc<Mutex<Backlog>>,
    /// True while `label_line` is shedding new lines because the embedding
    /// queue backed up past `backlog_limit` (spec 自动退回); cleared on the
    /// next accepted line, so the caller can report the fallback and its
    /// recovery.
    shedding: AtomicBool,
    next_ticket: AtomicU64,
    config: IdentityConfig,
}

impl SpeakerIdentity {
    /// Start the engine on a dedicated inference thread.
    pub(crate) fn spawn(config: IdentityConfig, embedder: Box<dyn Embedder>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Job>(64);
        let pending = Arc::new(Mutex::new(Vec::new()));
        let adoptions = Arc::new(Mutex::new(Vec::new()));
        let rewrites = Arc::new(Mutex::new(Vec::new()));
        let live: Arc<Mutex<[Option<ProbeLabel>; 2]>> = Arc::new(Mutex::new([None, None]));
        let backlog = Arc::new(Mutex::new(Backlog {
            inflight: 0,
            oldest: None,
        }));
        let worker = {
            let adoptions = Arc::clone(&adoptions);
            let rewrites = Arc::clone(&rewrites);
            let backlog = Arc::clone(&backlog);
            let live = Arc::clone(&live);
            std::thread::Builder::new()
                .name("speaker-identity".into())
                .spawn(move || {
                    let mut core = IdentityCore::new(config, embedder);
                    while let Ok(job) = rx.recv() {
                        match job {
                            Job::Line { req, reply, log } => {
                                let label = core.label_line(&req);
                                rewrites.lock().expect("rewrites poisoned").append(
                                    &mut core.diarization.clusters[side_index(Side::Far)].key_rewrites);
                                if let LineLog::Shadow(uia) = log {
                                    log_shadow_line(req.start_ms, req.end_ms, label.as_ref(), uia.as_deref());
                                }
                                if !core.adoptions.is_empty() {
                                    adoptions
                                        .lock()
                                        .expect("adoptions poisoned")
                                        .append(&mut core.adoptions);
                                }
                                backlog.lock().expect("backlog poisoned").complete();
                                // A dropped sender signals "no audio label".
                                if let Some(label) = label {
                                    let _ = reply.send(label);
                                }
                            }
                            Job::Probe { req } => {
                                let i = side_index(req.side);
                                let label = core.probe_live(&req);
                                live.lock().expect("live state poisoned")[i] = label;
                                backlog.lock().expect("backlog poisoned").complete();
                            }
                            Job::Centroid { side, key, reply } => {
                                // A read of the current clusterer; no backlog entry, so
                                // it never counts as outstanding inference work.
                                let _ = reply.send(core.diarization.centroid(side, &key));
                            }
                            Job::Finish => {
                                core.finish();
                                rewrites.lock().expect("rewrites poisoned").append(
                                    &mut core.diarization.clusters[side_index(Side::Far)].key_rewrites);
                                break;
                            }
                        }
                    }
                    core.diarization
                })
                .ok()
        };
        Self {
            tx,
            worker: Mutex::new(worker),
            pending,
            adoptions,
            rewrites,
            live,
            backlog,
            shedding: AtomicBool::new(false),
            next_ticket: AtomicU64::new(0),
            config,
        }
    }

    /// Submit a line for attribution. Returns `None` when the engine is
    /// shedding (backlog past the limit) or its queue is full: the line then
    /// lands with no audio label and falls back to UIA.
    pub(crate) fn label_line(&self, req: LineRequest) -> Option<LineTicket> {
        self.submit(req, LineLog::Silent)
    }

    pub(crate) fn shadow_line(&self, req: LineRequest, uia: Option<String>) -> Option<LineTicket> {
        self.submit(req, LineLog::Shadow(uia))
    }

    fn submit(&self, req: LineRequest, log: LineLog) -> Option<LineTicket> {
        let age = self.backlog.lock().expect("backlog poisoned").age();
        if age.is_some_and(|a| a >= self.config.backlog_limit) {
            log::warn!("speaker identity backlog {age:?}; shedding line attribution");
            self.shedding.store(true, Ordering::Relaxed);
            return None;
        }
        let (reply, rx) = mpsc::sync_channel(1);
        let ticket = LineTicket {
            id: self.next_ticket.fetch_add(1, Ordering::Relaxed),
            span: (req.start_ms, req.end_ms),
        };
        self.backlog.lock().expect("backlog poisoned").submit();
        if self.tx.try_send(Job::Line { req, reply, log }).is_err() {
            self.backlog.lock().expect("backlog poisoned").complete();
            log::warn!("speaker identity queue full; shedding line attribution");
            self.shedding.store(true, Ordering::Relaxed);
            return None;
        }
        self.pending
            .lock()
            .expect("pending poisoned")
            .push((ticket, rx));
        self.shedding.store(false, Ordering::Relaxed);
        Some(ticket)
    }

    /// Whether new lines are currently being shed because the embedding
    /// queue backed up past `backlog_limit` (spec 自动退回). False once a
    /// later line is accepted again.
    pub(crate) fn is_shedding(&self) -> bool {
        self.shedding.load(Ordering::Relaxed)
    }

    /// Wait at most `timeout` for a line's label. On timeout the line stays
    /// pending and its late label is picked up by `drain_backfills`.
    pub(crate) fn wait_label(&self, ticket: LineTicket, timeout: Duration) -> Option<LineLabel> {
        let rx = {
            let mut pending = self.pending.lock().expect("pending poisoned");
            let pos = pending.iter().position(|(id, _)| *id == ticket)?;
            pending.remove(pos).1
        };
        match rx.recv_timeout(timeout) {
            Ok(label) => Some(label),
            Err(RecvTimeoutError::Timeout) => {
                self.pending
                    .lock()
                    .expect("pending poisoned")
                    .push((ticket, rx));
                None
            }
            // No audio label (engine dropped the reply).
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Late labels for lines whose `wait_label` timed out (backfill).
    pub(crate) fn drain_backfills(&self) -> Vec<(LineTicket, LineLabel)> {
        let mut pending = self.pending.lock().expect("pending poisoned");
        let mut out = Vec::new();
        let mut i = 0;
        while i < pending.len() {
            match pending[i].1.try_recv() {
                Ok(label) => {
                    let (id, _) = pending.swap_remove(i);
                    out.push((id, label));
                }
                Err(TryRecvError::Empty) => i += 1,
                Err(TryRecvError::Disconnected) => {
                    pending.swap_remove(i);
                }
            }
        }
        out
    }

    /// Take the short lines attributed by subsequent embeddings since the last drain.
    pub(crate) fn drain_adoptions(&self) -> Vec<Adoption> {
        std::mem::take(&mut *self.adoptions.lock().expect("adoptions poisoned"))
    }

    pub(crate) fn drain_key_rewrites(&self) -> Vec<(String, String, usize)> {
        std::mem::take(&mut *self.rewrites.lock().expect("rewrites poisoned"))
    }

    /// Fire-and-forget live probe; the debounced result is read back with
    /// `live_label`. Probes are shed first under backlog.
    pub(crate) fn probe_live(&self, req: ProbeRequest) {
        let age = self.backlog.lock().expect("backlog poisoned").age();
        if age.is_some_and(|a| a >= self.config.probe_shed_after) {
            return;
        }
        self.backlog.lock().expect("backlog poisoned").submit();
        if self.tx.try_send(Job::Probe { req }).is_err() {
            self.backlog.lock().expect("backlog poisoned").complete();
        }
    }

    /// Current debounced live label for a side (design D8), if any.
    pub(crate) fn live_label(&self, side: Side) -> Option<ProbeLabel> {
        self.live.lock().expect("live state poisoned")[side_index(side)].clone()
    }

    /// A resolved cluster's voiceprint on `side`, read from the worker thread
    /// (design D5/D9). `None` when the worker is busy past the label timeout or
    /// the cluster has no centroid yet.
    pub(crate) fn cluster_centroid(&self, side: Side, key: &str) -> Option<Vec<f32>> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .try_send(Job::Centroid { side, key: key.to_owned(), reply })
            .ok()?;
        rx.recv_timeout(LINE_TIMEOUT).ok().flatten()
    }

    /// Stop the worker (reclusters once) and wait for it to exit.
    pub(crate) fn finish(&self) -> Option<Diarization> {
        let _ = self.tx.send(Job::Finish);
        self.worker.lock().expect("worker poisoned").take()?.join().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real-model integration: the production embedder must place two
    /// same-voice lines in one cluster and a different voice in another.
    /// Reuses the SAPI TTS fixtures from task 3.7.
    #[test]
    fn campplus_embedder_clusters_same_voice_lines_together() {
        let model = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("resources/models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx");
        let embedder = CampplusEmbedder::load(&model).expect("model should load and self-check");
        let mut core = IdentityCore::new(IdentityConfig::new(4), Box::new(embedder));

        let line_of = |start_ms: u64, name: &str| {
            let samples = read_wav_samples(name);
            LineRequest {
                start_ms,
                end_ms: start_ms + samples.len() as u64 * 1000 / SAMPLE_RATE,
                near_share: Some(0.0),
                far_share: Some(1.0),
                near_samples: VoicedSamples::default(),
                far_samples: VoicedSamples::contiguous(start_ms, samples),
            }
        };
        let david_a = core.label_line(&line_of(0, "tts_david_a.wav")).unwrap();
        let david_b = core.label_line(&line_of(6000, "tts_david_b.wav")).unwrap();
        let zira = core.label_line(&line_of(12_000, "tts_zira_a.wav")).unwrap();
        assert_eq!(david_a.cluster_key, david_b.cluster_key);
        assert_ne!(david_a.cluster_key, zira.cluster_key);
    }

    /// Reads a 16 kHz mono WAV fixture from `testdata/`.
    fn read_wav_samples(name: &str) -> Vec<f32> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/listen/voice/testdata")
            .join(name);
        let mut reader = hound::WavReader::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        reader
            .samples::<i16>()
            .map(|s| s.expect("sample should decode") as f32 / i16::MAX as f32)
            .collect()
    }

    /// Scripted embedder: the centre sample selects the voice and its small perturbation.
    /// With a gate it blocks on the first `embed` (signalling `started`) until
    /// released, then stays open — so a test can hold the worker busy and
    /// still let it drain afterwards.
    struct ScriptedEmbedder {
        gate: Option<(SyncSender<()>, Receiver<()>)>,
        opened: bool,
    }

    impl ScriptedEmbedder {
        fn plain() -> Self {
            Self {
                gate: None,
                opened: false,
            }
        }
    }

    impl Embedder for ScriptedEmbedder {
        fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>, String> {
            if let Some((started, gate)) = &self.gate {
                if !self.opened {
                    let _ = started.send(());
                    let _ = gate.recv();
                    self.opened = true;
                }
            }
            let marker = samples[samples.len() / 2];
            let voice = marker.round() as usize;
            let mut embedding = vec![0.0; 4];
            embedding[voice - 1] = 1.0;
            embedding[3] = marker - voice as f32;
            Ok(embedding)
        }
    }

    /// A contiguous voiced interval starting on the session clock.
    fn line(start_ms: u64, end_ms: u64, side: Side, voice: f32) -> LineRequest {
        let samples = VoicedSamples::contiguous(start_ms, vec![voice; ((end_ms - start_ms) * 16) as usize]);
        match side {
            Side::Near => LineRequest {
                start_ms,
                end_ms,
                near_share: Some(1.0),
                far_share: Some(0.0),
                near_samples: samples,
                far_samples: VoicedSamples::default(),
            },
            Side::Far => LineRequest {
                start_ms,
                end_ms,
                near_share: Some(0.0),
                far_share: Some(1.0),
                near_samples: VoicedSamples::default(),
                far_samples: samples,
            },
        }
    }

    #[test]
    fn dominant_side_requires_evidence_and_overlap_requires_two_strong_sides() {
        let core = IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        let mut req = line(0, 2000, Side::Far, 1.0);
        for (near, far, expected) in [
            (None, Some(0.86), Some((Side::Far, false))),
            (Some(0.0), Some(0.4998), Some((Side::Far, false))),
            (Some(0.6), Some(0.55), Some((Side::Near, true))),
            (Some(0.1), Some(0.15), None),
            (Some(0.3), None, Some((Side::Near, false))),
            (Some(0.5), Some(0.5), Some((Side::Far, true))),
            (None, Some(0.2), Some((Side::Far, false))),
        ] {
            req.near_share = near;
            req.far_share = far;
            assert_eq!(core.pick_side(&req), expected, "near={near:?} far={far:?}");
        }
    }

    fn short_line(start_ms: u64, end_ms: u64, side: Side) -> LineRequest {
        let mut req = line(start_ms, end_ms, side, 1.0);
        req.near_samples.pcm.truncate(SAMPLE_RATE as usize);
        req.far_samples.pcm.truncate(SAMPLE_RATE as usize);
        req
    }

    #[test]
    fn opening_far_lines_adopt_both_short_lines_and_keep_the_same_cluster() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        for (start, end, near, far) in [(5530, 7770, None, 0.86), (6650, 10010, Some(0.0), 0.86)] {
            let mut req = short_line(start, end, Side::Far);
            req.near_share = near;
            req.far_share = Some(far);
            assert!(core.label_line(&req).is_none());
            assert!(core.adoptions.is_empty());
        }
        let mut third = line(8890, 14490, Side::Far, 1.0);
        third.far_share = Some(0.90);
        let label = core.label_line(&third).unwrap();
        assert_eq!((label.side, label.cluster_key.as_str()), (Side::Far, "s0"));
        let adopted = std::mem::take(&mut core.adoptions);
        assert_eq!(adopted.len(), 2);
        for (a, range) in adopted.iter().zip([(6650, 10010), (5530, 7770)]) {
            assert_eq!((a.start_ms, a.end_ms), range);
            assert_eq!(a.label.side, Side::Far);
            assert_eq!(a.label.cluster_key, label.cluster_key);
            assert_eq!(a.label.display_index, label.display_index);
            assert_eq!(a.label.confidence, label.confidence);
            assert!(!a.label.is_overlapping);
        }
        for (start, end, far) in [(13370, 16730, 0.84), (15610, 20090, 0.4998)] {
            let mut req = line(start, end, Side::Far, 1.0);
            req.far_share = Some(far);
            let label = core.label_line(&req).unwrap();
            assert_eq!((label.side, label.cluster_key.as_str()), (Side::Far, "s0"));
            assert!(core.adoptions.is_empty());
        }
    }

    #[test]
    fn adoption_expires_old_lines_before_following_the_chain() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        for (start, end) in [(0, 1000), (2000, 3000), (5000, 10_000)] {
            assert!(core
                .label_line(&short_line(start, end, Side::Far))
                .is_none());
        }
        core.label_line(&line(11_001, 15_001, Side::Far, 1.0))
            .unwrap();
        let ends: Vec<_> = core.adoptions.iter().map(|a| a.end_ms).collect();
        // The 2 s gap is inclusive. Only the oldest link expired (by 1 ms).
        assert_eq!(ends, vec![10_000, 3000]);
    }

    #[test]
    fn far_embedding_leaves_near_short_line_for_a_near_embedding() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        assert!(core.label_line(&short_line(0, 1000, Side::Near)).is_none());
        core.label_line(&line(1000, 5000, Side::Far, 1.0)).unwrap();
        assert!(core.adoptions.is_empty());
        core.label_line(&line(2000, 6000, Side::Near, 1.0)).unwrap();
        assert_eq!(core.adoptions.len(), 1);
        assert_eq!(core.adoptions[0].label.side, Side::Near);
    }

    #[test]
    fn inherited_label_leaves_adjacent_short_line_for_an_embedding() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        core.label_line(&line(0, 4000, Side::Far, 1.0)).unwrap();
        assert!(core
            .label_line(&short_line(6100, 7100, Side::Far))
            .is_none());
        // An overlapping line submitted later still has a recent labelled neighbour.
        let inherited = core.label_line(&short_line(6000, 7000, Side::Far)).unwrap();
        assert_eq!(inherited.cluster_key, "s0");
        assert!(core.adoptions.is_empty());
        core.label_line(&line(7100, 9100, Side::Far, 1.0)).unwrap();
        assert_eq!(core.adoptions.len(), 1);
        assert_eq!(core.adoptions[0].start_ms, 6100);
    }

    #[test]
    fn line_picks_side_by_share_and_assigns_cluster() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        // Far-only: two different voices -> s0 then s1.
        let a = core.label_line(&line(0, 4000, Side::Far, 1.0)).unwrap();
        let b = core.label_line(&line(4000, 8000, Side::Far, 2.0)).unwrap();
        assert_eq!((a.side, a.cluster_key.as_str()), (Side::Far, "s0"));
        assert_eq!((b.cluster_key.as_str(), b.display_index), ("s1", 2));
        assert!(a.confidence > 0.99);
        assert!(!a.is_overlapping);

        // Near-only lines cluster independently of the far side.
        let n = core.label_line(&line(8000, 12_000, Side::Near, 1.0)).unwrap();
        assert_eq!((n.side, n.cluster_key.as_str(), n.display_index), (Side::Near, "s0", 1));
    }

    #[test]
    fn both_sides_voiced_takes_larger_share_and_guards_the_near_side() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        let near_larger = LineRequest {
            near_share: Some(0.9),
            far_share: Some(0.6),
            far_samples: VoicedSamples::contiguous(0, vec![2.0; (SAMPLE_RATE * 4) as usize]),
            ..line(0, 4000, Side::Near, 1.0)
        };
        // Near would win on share, but the far side is voiced: echo
        // protection withholds the near embedding, so there is no audio
        // label (UIA still marks the overlap from the shares).
        assert!(core.label_line(&near_larger).is_none());

        // Far larger: the far side is attributed and flagged overlapping.
        let far_larger = LineRequest {
            near_share: Some(0.6),
            far_share: Some(0.9),
            ..near_larger
        };
        let label = core.label_line(&far_larger).unwrap();
        assert!(label.is_overlapping);
        assert_eq!(label.side, Side::Far);

        // Far quiet: the near embedding is taken normally.
        let near_only = LineRequest {
            near_share: Some(0.9),
            far_share: Some(0.1),
            ..far_larger
        };
        let label = core.label_line(&near_only).unwrap();
        assert_eq!((label.side, label.is_overlapping), (Side::Near, false));
    }

    #[test]
    fn first_mixed_line_discovers_three_voices_and_splits_at_their_turns() {
        let mut core = IdentityCore::new(IdentityConfig::new(8), Box::new(ScriptedEmbedder::plain()));
        let mut req = line(2000, 17_000, Side::Far, 1.0);
        for (second, pcm) in req.far_samples.pcm.chunks_mut(SAMPLE_RATE as usize).enumerate() {
            let voice = match second { 0..=3 | 11..=14 => 1.0, 4..=7 => 2.0, _ => 3.0 };
            pcm.fill(voice + 0.01 * ((second % 3) as f32 - 1.0));
        }
        let online = core.label_line(&req).unwrap();
        assert!(online.is_overlapping);
        let mut start = req.end_ms;
        for (voice, ms) in [(2.0, 1000), (3.0, 2000), (1.0, 3000), (2.0, 4000)] {
            assert!(core.label_line(&line(start, start + ms, Side::Far, voice)).is_some());
            start += ms;
        }
        core.finish();
        let result = core.diarization.line(Side::Far, 2000, 17_000).unwrap();
        for label in [&online, &result] {
            assert_eq!(label.pieces.len(), 4);
            let keys: Vec<_> = label.pieces.iter().map(|p| p.cluster_key.as_str()).collect();
            assert_eq!(keys, ["s0", "s1", "s2", "s0"]);
            for (p, cut) in label.pieces.iter().zip([6000, 10_000, 13_000, 17_000]) {
                assert!(p.end_ms.abs_diff(cut) <= 1000);
                assert!(p.confidence > 0.99);
            }
            let dominant = label.pieces.iter().max_by_key(|p| p.end_ms - p.start_ms).unwrap();
            assert_eq!(label.cluster_key, dominant.cluster_key);
            assert_eq!(label.display_index, dominant.display_index);
            assert_eq!(label.confidence, dominant.confidence);
        }
        assert!(core.diarization.side(Side::Far).summary().starts_with("clusters=3 "));
    }

    #[test]
    fn single_voice_keeps_one_cluster_and_one_piece_per_line() {
        let mut core = IdentityCore::new(IdentityConfig::new(8), Box::new(ScriptedEmbedder::plain()));
        for (start, end) in [(0, 4000), (4000, 14_000), (15_000, 16_000)] {
            let label = core.label_line(&line(start, end, Side::Far, 1.0)).unwrap();
            assert_eq!(label.cluster_key, "s0");
            assert!(!label.is_overlapping);
            assert_eq!(label.pieces.len(), 1);
            assert_eq!((label.pieces[0].start_ms, label.pieces[0].end_ms), (start, end));
        }
        core.finish();
        assert!(core.diarization.side(Side::Far).summary().starts_with("clusters=1 [s0 100%]"));
    }

    #[test]
    fn a_candidate_confirmed_on_a_later_line_reassigns_earlier_windows() {
        let mut core = IdentityCore::new(IdentityConfig::new(8), Box::new(ScriptedEmbedder::plain()));
        core.label_line(&line(0, 4000, Side::Far, 1.0)).unwrap();
        let b = line(4000, 7000, Side::Far, 2.0);
        let pending = core.label_line(&b).unwrap();
        assert_eq!(pending.cluster_key, "s0");
        assert_eq!(pending.confidence, 0.0);
        // Re-reading the same two windows cannot confirm a third vote.
        assert_eq!(core.label_line(&b).unwrap().cluster_key, "s0");
        assert_eq!(core.diarization.side(Side::Far).alive_count(), 1);
        let confirmed = core.label_line(&line(7000, 8500, Side::Far, 2.0)).unwrap();
        assert_eq!(confirmed.cluster_key, "s1");
        core.finish();
        let earlier = core.diarization.line(Side::Far, 4000, 7000).unwrap();
        assert_eq!(earlier.cluster_key, "s1");
        assert_eq!(earlier.confidence, 1.0);
        assert_eq!(earlier.pieces.len(), 1);
    }

    #[test]
    fn short_line_inherits_recent_same_side_cluster_or_falls_back() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        let full = core.label_line(&line(0, 4000, Side::Far, 1.0)).unwrap();

        // A short line starting 2 s after the neighbour inherits the cluster.
        let short = short_line(6000, 7000, Side::Far);
        let inherited = core.label_line(&short).unwrap();
        assert_eq!(inherited.cluster_key, full.cluster_key);
        assert_eq!(inherited.side, Side::Far);

        // ...but a short line with no recent neighbour gets no label.
        let orphan = short_line(30_000, 31_000, Side::Far);
        assert!(core.label_line(&orphan).is_none());
    }

    #[test]
    fn no_voice_evidence_returns_no_label() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        let req = LineRequest {
            near_share: None,
            far_share: Some(0.1),
            ..line(0, 2000, Side::Far, 1.0)
        };
        assert!(core.label_line(&req).is_none());
    }

    #[test]
    fn probe_switches_only_after_two_consistent_runs() {
        let mut core =
            IdentityCore::new(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        core.label_line(&line(0, 4000, Side::Far, 1.0)).unwrap();
        core.label_line(&line(4000, 8000, Side::Far, 2.0)).unwrap();

        let probe = |v: f32| ProbeRequest {
            side: Side::Far,
            samples: vec![v; SAMPLE_RATE as usize],
        };
        // One probe is not enough to switch.
        assert!(core.probe_live(&probe(2.0)).is_none());
        // The second consistent probe publishes s1.
        let stable = core.probe_live(&probe(2.0)).unwrap();
        assert_eq!(stable.cluster_key.as_deref(), Some("s1"));
        assert_eq!(stable.display_index, Some(2));
        // A different voice resets the run and keeps the last stable label.
        let held = core.probe_live(&probe(1.0)).unwrap();
        assert_eq!(held.cluster_key.as_deref(), Some("s1"));
    }

    // The wrapper answers in time when the worker is idle.
    #[test]
    fn wait_label_returns_when_result_is_ready() {
        let identity =
            SpeakerIdentity::spawn(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        let ticket = identity.label_line(line(0, 4000, Side::Far, 1.0)).unwrap();
        let label = identity.wait_label(ticket, LINE_TIMEOUT).unwrap();
        assert_eq!(label.cluster_key, "s0");
        identity.finish();
    }

    #[test]
    fn worker_publishes_the_eight_latest_short_lines_before_replying() {
        let identity =
            SpeakerIdentity::spawn(IdentityConfig::new(4), Box::new(ScriptedEmbedder::plain()));
        // Submit nested lines with decreasing end times.
        for i in 0..9 {
            let req = short_line(i * 100, 3000 - i * 100, Side::Far);
            let ticket = identity.label_line(req).unwrap();
            assert!(identity.wait_label(ticket, LINE_TIMEOUT).is_none());
        }
        let mut req = line(3100, 7100, Side::Far, 1.0);
        req.near_share = Some(0.6);
        let ticket = identity.label_line(req).unwrap();
        assert!(
            identity
                .wait_label(ticket, LINE_TIMEOUT)
                .unwrap()
                .is_overlapping
        );
        let adopted = identity.drain_adoptions();
        let ends: Vec<_> = adopted.iter().map(|a| a.end_ms).collect();
        assert_eq!(ends, vec![3000, 2900, 2800, 2700, 2600, 2500, 2400, 2300]);
        assert!(adopted.iter().all(|a| !a.label.is_overlapping));
        assert!(identity.drain_adoptions().is_empty());
        assert!(identity.drain_backfills().is_empty());
        identity.finish();
    }

    // A slow embedding makes `wait_label` time out; the same ticket still
    // yields the label later through `drain_backfills` (row lands untagged,
    // then backfills).
    #[test]
    fn timed_out_line_is_backfilled_later() {
        let (started_tx, started_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let embedder = ScriptedEmbedder {
            gate: Some((started_tx, release_rx)),
            opened: false,
        };
        let identity = SpeakerIdentity::spawn(IdentityConfig::new(4), Box::new(embedder));

        let ticket = identity.label_line(line(0, 4000, Side::Far, 1.0)).unwrap();
        // The worker is now blocked inside `embed`.
        started_rx.recv().unwrap();
        assert!(identity.wait_label(ticket, Duration::from_millis(20)).is_none());

        release_tx.send(()).unwrap();
        let mut backfilled = None;
        for _ in 0..200 {
            if let Some((t, label)) = identity.drain_backfills().into_iter().next() {
                backfilled = Some((t, label));
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (back_ticket, label) = backfilled.expect("late label should be backfilled");
        assert_eq!(back_ticket, ticket);
        assert_eq!(label.cluster_key, "s0");
        identity.finish();
    }

    // Past the backlog limit new lines are shed: no ticket, so the caller
    // falls back to UIA immediately.
    #[test]
    fn backlog_sheds_lines_past_the_limit() {
        let (started_tx, started_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let embedder = ScriptedEmbedder {
            gate: Some((started_tx, release_rx)),
            opened: false,
        };
        let mut config = IdentityConfig::new(4);
        config.backlog_limit = Duration::from_millis(40);
        let identity = SpeakerIdentity::spawn(config, Box::new(embedder));

        // First line enters the worker and blocks there, holding the backlog
        // open.
        assert!(!identity.is_shedding());
        identity.label_line(line(0, 2000, Side::Far, 1.0)).unwrap();
        started_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(80));
        // Backlog age now exceeds the limit: the next line is shed and the
        // fallback flag latches.
        assert!(identity.label_line(line(3000, 5000, Side::Far, 2.0)).is_none());
        assert!(identity.is_shedding());

        // Once the worker drains, a new line is accepted again and the
        // fallback clears (spec 自动退回: 积压清空后恢复).
        release_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(identity.label_line(line(6000, 8000, Side::Far, 1.0)).is_some());
        assert!(!identity.is_shedding());
        identity.finish();
    }

    // Probes are shed before lines: a shorter threshold stops probing while
    // lines are still accepted.
    #[test]
    fn probes_are_shed_before_lines() {
        let (started_tx, started_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let embedder = ScriptedEmbedder {
            gate: Some((started_tx, release_rx)),
            opened: false,
        };
        let mut config = IdentityConfig::new(4);
        config.probe_shed_after = Duration::from_millis(30);
        config.backlog_limit = Duration::from_secs(60);
        let identity = SpeakerIdentity::spawn(config, Box::new(embedder));

        identity.label_line(line(0, 2000, Side::Far, 1.0)).unwrap();
        started_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        // Past the probe threshold the probe is dropped (live label stays
        // empty)...
        identity.probe_live(ProbeRequest {
            side: Side::Far,
            samples: vec![1.0; SAMPLE_RATE as usize],
        });
        assert!(identity.live_label(Side::Far).is_none());
        // ...but a line is still accepted (backlog far below its limit).
        assert!(identity.label_line(line(6000, 8000, Side::Far, 1.0)).is_some());
        release_tx.send(()).unwrap();
        identity.finish();
    }
}
