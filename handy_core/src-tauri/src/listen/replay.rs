// Offline replay and scoring harness for speaker attribution (tasks 5.1/5.3).
//
// Feeds a recorded pair of 16 kHz mono WAVs (near/far) through the real
// per-side VAD + raw-sample ring (`SideTap`) and the identity engine
// (`SpeakerIdentity`), so a meeting can be inspected (5.1) and scored against
// a known reference (5.3) without running ASR. Both cases are ignored by
// default; run with:
//
//   LISTEN_REPLAY_NEAR=near.wav LISTEN_REPLAY_FAR=far.wav \
//     cargo test --lib listen::replay -- --ignored --nocapture
//
//   LISTEN_SCORE_DIR=<dir with near.wav, far.wav, ground_truth.json> \
//     cargo test --lib listen::replay -- --ignored --nocapture
//
// Lines are cut by the production endpointer (`TrackSegmenter`) over the
// summed stream, so the replay reproduces the boundaries the live pipeline
// would produce without running ASR. The tap channel is a rendezvous
// (capacity 0), so `send` returns only once the worker has consumed every
// earlier frame: a query right after a send sees exactly the audio fed so
// far, and per-line flushing keeps queries inside the 90 s ring.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::time::Duration;

use serde::Deserialize;

use crate::audio_toolkit::audio::{
    next_session_id, ExternalAudioFrame, ReadySegment, SessionOptions, TrackId, TrackSegmenter,
};
use crate::audio_toolkit::vad::{SileroVad, VoiceActivityDetector};

use super::mixer::{ms_to_sample, sample_to_ms, MixerTapFrame};
use super::session::{line_request, SessionSegment, FAR_SOFT_CAP};
use super::side_tap::{Side, SideTap};
use super::voice::embedding::cosine_similarity;
use super::voice::identity::{
    dominant_piece, dominant_side, CampplusEmbedder, Embedder, IdentityConfig, LineLabel,
    SpeakerIdentity,
};

/// Working sample rate of both input WAVs (the replay premise).
const SAMPLE_RATE: u32 = 16_000;
/// One feed step: the VAD frame size, so both sides and the endpointer stay
/// aligned on 30 ms ticks.
const FRAME_MS: u64 = 30;
/// Trailing silence appended to both sides so the last line's post-margin
/// still falls inside the tap ring.
const TAIL_PAD_MS: u64 = 600;
/// A line is attributed once the feed has passed its end by this much, so
/// `slice` never asks for audio that has not been fed. Must exceed the line
/// post-margin (200 ms) plus one feed step.
const QUERY_LAG_MS: u64 = 400;
/// The replay feeds audio far faster than realtime, so waiting only the
/// production `LINE_TIMEOUT` (400 ms) would pile up the embedding queue and
/// shed lines that a realtime session easily keeps up with. Wait long enough
/// to always collect the engine's intended label; a genuine "no audio label"
/// drops the reply and returns immediately, so this only bounds the slow path.
const REPLAY_LINE_WAIT: Duration = Duration::from_secs(30);
// Production defaults, mirrored from `session.rs` / `managers/audio.rs`: those
// constants are private upstream, so the harness repeats them instead of
// widening their visibility.
const ENDPOINT_SILENCE_MS: u64 = 450;
const MAX_SEGMENT_MS: u64 = 12_000;
const VAD_THRESHOLD: f32 = 0.3;
const EMBEDDING_MODEL: &str = "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";
const VAD_MODEL: &str = "silero_vad_v4.onnx";

/// One closed, attributed line: its session-timeline span, the per-side voiced
/// shares the engine saw (for diagnostics/fitting) and its label (`None` = no
/// audio label, so the row falls back to UIA).
struct AttributedLine {
    start_ms: u64,
    end_ms: u64,
    near_share: Option<f64>,
    far_share: Option<f64>,
    label: Option<LineLabel>,
}

struct Replay {
    lines: Vec<AttributedLine>,
    near_clusters: usize,
    far_clusters: usize,
}

#[test]
#[ignore = "offline replay harness: set LISTEN_REPLAY_NEAR and LISTEN_REPLAY_FAR to run"]
fn replays_a_wav_pair_through_the_attribution_chain() {
    let (near_path, far_path) = match (
        std::env::var("LISTEN_REPLAY_NEAR"),
        std::env::var("LISTEN_REPLAY_FAR"),
    ) {
        (Ok(near), Ok(far)) => (PathBuf::from(near), PathBuf::from(far)),
        _ => {
            eprintln!("skipped: set LISTEN_REPLAY_NEAR and LISTEN_REPLAY_FAR to 16 kHz mono WAVs");
            return;
        }
    };

    let replay = run_chain(&read_mono_wav(&near_path), &read_mono_wav(&far_path));
    let lines = &replay.lines;

    let mut attributed: Vec<(Side, String)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        match &line.label {
            Some(label) => {
                println!(
                    "line {:>3}  {:>6}-{:<6} ms  side={:<4} cluster={:<4} idx={} conf={:.3} overlap={}",
                    i + 1,
                    line.start_ms,
                    line.end_ms,
                    format!("{:?}", label.side),
                    label.cluster_key,
                    label.display_index,
                    label.confidence,
                    label.is_overlapping
                );
                attributed.extend(label.pieces.iter().map(|p| (label.side, p.cluster_key.clone())));
            }
            None => println!(
                "line {:>3}  {:>6}-{:<6} ms  no audio label (UIA fallback)",
                i + 1,
                line.start_ms,
                line.end_ms
            ),
        }
    }

    // Each side keeps its own cluster space, so collect per side.
    let mut near_clusters: BTreeSet<&String> = BTreeSet::new();
    let mut far_clusters: BTreeSet<&String> = BTreeSet::new();
    for (side, cluster) in &attributed {
        match side {
            Side::Near => near_clusters.insert(cluster),
            Side::Far => far_clusters.insert(cluster),
        };
    }
    println!(
        "summary: {} lines, {} attributed; near clusters={:?} far clusters={:?}",
        lines.len(),
        lines.iter().filter(|line| line.label.is_some()).count(),
        near_clusters,
        far_clusters
    );
}

/// Reference produced by `testdata/synthesize_meeting.py` (task 5.2). Unknown
/// fields are ignored, so the generator may add more without breaking this.
#[derive(Deserialize)]
struct GroundTruth {
    near_speakers: Vec<String>,
    far_speakers: Vec<String>,
    utterances: Vec<Utterance>,
}

#[derive(Deserialize)]
struct Utterance {
    /// "near" or "far".
    side: String,
    speaker: String,
    start_ms: u64,
    end_ms: u64,
    text: String,
}

/// Scores the replay chain against the generator's ground truth (task 5.3):
/// cluster-count error, line-level attribution accuracy and per-side
/// same/different-speaker EER. Thresholds come from design G1.
#[test]
#[ignore = "5.3 scorer: set LISTEN_SCORE_DIR to a dir with near.wav, far.wav, ground_truth.json"]
fn scores_a_synthetic_meeting_against_ground_truth() {
    let dir = match std::env::var("LISTEN_SCORE_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => {
            eprintln!("skipped: set LISTEN_SCORE_DIR to the generator output directory");
            return;
        }
    };
    let truth_path = dir.join("ground_truth.json");
    let truth: GroundTruth = serde_json::from_str(
        &std::fs::read_to_string(&truth_path)
            .unwrap_or_else(|e| panic!("{}: {e}", truth_path.display())),
    )
    .unwrap_or_else(|e| panic!("{} does not parse: {e}", truth_path.display()));
    let near = read_mono_wav(&dir.join("near.wav"));
    let far = read_mono_wav(&dir.join("far.wav"));

    let replay = run_chain(&near, &far);
    let m = metrics(&replay, &truth);

    // EER per side: the two conditions (clean mic vs lossy loopback) differ,
    // and a speaker only ever appears on one side.
    let near_eer = equal_error_rate(&embed_utterances(&near, &truth.utterances, "near"));
    let far_eer = equal_error_rate(&embed_utterances(&far, &truth.utterances, "far"));

    println!("=== listen speaker attribution: 5.3 metrics ===");
    println!("corpus: LibriSpeech (en, CC BY 4.0)   dir: {}", dir.display());
    println!(
        "lines: {}  attributed: {}  coverage: {:.0}%",
        m.lines,
        m.attributed,
        m.coverage()
    );
    println!(
        "cluster-count error: near true={} detected={} ({:+}); far true={} detected={} ({:+}); sum|delta|={}  [G1 <= 1]",
        m.near_true,
        m.near_detected,
        m.near_delta(),
        m.far_true,
        m.far_detected,
        m.far_delta(),
        m.delta_error(),
    );
    println!(
        "line attribution accuracy: {}/{} = {:.1}%  [G1 >= 85%]",
        m.correct,
        m.referenced,
        m.accuracy()
    );
    match near_eer {
        Some((eer, threshold)) => println!("EER (near): {:.1}% @ cos >= {:.3}", eer * 100.0, threshold),
        None => println!("EER (near): n/a (needs >= 2 speakers with repeated turns)"),
    }
    match far_eer {
        Some((eer, threshold)) => println!("EER (far):  {:.1}% @ cos >= {:.3}", eer * 100.0, threshold),
        None => println!("EER (far):  n/a (needs >= 2 speakers with repeated turns)"),
    }
    println!("profile misnaming rate: n/a (voice profiles arrive in task 6.5)");
    println!("G1 {}", if m.passes_g1() { "PASS" } else { "FAIL" });
    assert!(m.passes_g1(), "G1 requires cluster-count error <= 1 and accuracy >= 85%");
}

/// Metric bundle shared by the 5.3 scorer and the 5.5 fitting harness.
struct Metrics {
    lines: usize,
    attributed: usize,
    near_true: usize,
    near_detected: usize,
    far_true: usize,
    far_detected: usize,
    correct: usize,
    referenced: usize,
}

impl Metrics {
    fn coverage(&self) -> f64 {
        percent(self.attributed, self.lines)
    }

    fn accuracy(&self) -> f64 {
        percent(self.correct, self.referenced)
    }

    fn near_delta(&self) -> i64 {
        self.near_detected as i64 - self.near_true as i64
    }

    fn far_delta(&self) -> i64 {
        self.far_detected as i64 - self.far_true as i64
    }

    /// G1 cluster-count error: sum of the absolute per-side deltas.
    fn delta_error(&self) -> u64 {
        self.near_delta().unsigned_abs() + self.far_delta().unsigned_abs()
    }

    /// G1 gates: cluster-count error <= 1 and line accuracy >= 85%.
    fn passes_g1(&self) -> bool {
        self.delta_error() <= 1 && self.accuracy() >= 85.0
    }
}

fn metrics(replay: &Replay, truth: &GroundTruth) -> Metrics {
    let lines = &replay.lines;
    let attributed = lines.iter().filter(|l| l.label.is_some()).count();
    let reference = reference_speakers(lines, truth);
    let (correct, referenced) = score_lines(lines, &reference);
    Metrics {
        lines: lines.len(),
        attributed,
        near_true: truth.near_speakers.len(),
        near_detected: replay.near_clusters,
        far_true: truth.far_speakers.len(),
        far_detected: replay.far_clusters,
        correct,
        referenced,
    }
}

/// Fits the attribution thresholds on the validation set (task 5.5): the
/// side-voiced threshold (the coverage lever — it decides when a line has any
/// audio label at all), the greedy assignment threshold (join vs new cluster)
/// and the agglomeration stop threshold (over/under-split). Prints one row per
/// combination and recommends the best G1-passing one by coverage.
#[test]
#[ignore = "5.5 fitting: set LISTEN_SCORE_DIR to a dir with near.wav, far.wav, ground_truth.json"]
fn fits_attribution_thresholds_on_the_validation_set() {
    let dir = match std::env::var("LISTEN_SCORE_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => {
            eprintln!("skipped: set LISTEN_SCORE_DIR to the generator output directory");
            return;
        }
    };
    let truth_path = dir.join("ground_truth.json");
    let truth: GroundTruth = serde_json::from_str(
        &std::fs::read_to_string(&truth_path)
            .unwrap_or_else(|e| panic!("{}: {e}", truth_path.display())),
    )
    .unwrap_or_else(|e| panic!("{} does not parse: {e}", truth_path.display()));
    let near = read_mono_wav(&dir.join("near.wav"));
    let far = read_mono_wav(&dir.join("far.wav"));

    // `side_share_min` is the floor for a side to count as voiced: lowering it
    // admits more lines (higher coverage), raising it drops lines whose
    // winning share falls below. Sweep across and just below the default.
    const SIDE_MIN: [f64; 3] = [0.40, 0.50, 0.60];
    const ASSIGN: [f32; 2] = [0.60, 0.65];
    const MERGE: [f32; 3] = [0.68, 0.72, 0.76];

    println!("=== listen speaker attribution: 5.5 threshold fit ===");
    println!("dir: {}", dir.display());
    println!("side_min  assign  merge | lines attrib cover cluster_err near_d far_d accuracy");
    let mut best: Option<(f64, f32, f32, Metrics)> = None;
    for &side_min in &SIDE_MIN {
        for &assign in &ASSIGN {
            for &merge in &MERGE {
                let mut config = IdentityConfig::new(FAR_SOFT_CAP);
                config.side_share_min = side_min;
                config.cluster.join = assign;
                config.cluster.merge = merge;
                let replay = run_chain_with(&near, &far, config);
                let m = metrics(&replay, &truth);
                println!(
                    "  {:.2}    {:.2}   {:.2}  | {:>5} {:>6} {:>4.0}% {:>11} {:>6} {:>5} {:>6.1}%{}",
                    side_min,
                    assign,
                    merge,
                    m.lines,
                    m.attributed,
                    m.coverage(),
                    m.delta_error(),
                    m.near_delta(),
                    m.far_delta(),
                    m.accuracy(),
                    if m.passes_g1() { "  PASS" } else { "" },
                );
                if m.passes_g1()
                    && best.as_ref().map_or(true, |(_, _, _, b)| m.coverage() > b.coverage())
                {
                    best = Some((side_min, assign, merge, m));
                }
            }
        }
    }

    match best {
        Some((side_min, assign, merge, m)) => println!(
            "recommended: side_share_min={:.2} cluster.assign={:.2} cluster.merge={:.2} -> coverage {:.0}%, cluster_err {}, accuracy {:.1}%",
            side_min,
            assign,
            merge,
            m.coverage(),
            m.delta_error(),
            m.accuracy()
        ),
        None => println!("no combination passed G1; keep the current defaults"),
    }
}

/// Dumps per-line shares and labels for the default config, so an unattributed
/// line can be traced to its cause (neither side voiced enough, near dropped
/// by the echo guard, or no embedding). Diagnostic for task 5.5.
#[test]
#[ignore = "5.5 diagnostic: set LISTEN_SCORE_DIR to a dir with near.wav, far.wav, ground_truth.json"]
fn diagnoses_line_shares_on_the_validation_set() {
    let dir = match std::env::var("LISTEN_SCORE_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => {
            eprintln!("skipped: set LISTEN_SCORE_DIR to the generator output directory");
            return;
        }
    };
    let near = read_mono_wav(&dir.join("near.wav"));
    let far = read_mono_wav(&dir.join("far.wav"));
    let lines = run_chain(&near, &far).lines;

    println!("=== 5.5 line-share diagnostic (default config) ===");
    println!("  idx   span_ms      near  far   label");
    for (i, line) in lines.iter().enumerate() {
        let label = match &line.label {
            Some(l) => format!("{:?}/{}", l.side, l.cluster_key),
            None => "none".to_string(),
        };
        println!(
            "  {:>3}  {:>6}-{:<6} {:>5} {:>5}   {}",
            i + 1,
            line.start_ms,
            line.end_ms,
            share_str(line.near_share),
            share_str(line.far_share),
            label,
        );
    }
}

fn share_str(share: Option<f64>) -> String {
    share.map_or("--".to_string(), |v| format!("{v:.2}"))
}

/// Runs the replay chain over a padded copy of the two sides and returns every
/// closed non-boundary line with its label. Shared by 5.1 (inspection) and 5.3
/// (scoring).
fn run_chain(near: &[f32], far: &[f32]) -> Replay {
    run_chain_with(near, far, IdentityConfig::new(FAR_SOFT_CAP))
}

/// Same chain with an explicit engine configuration, so the fitting harness
/// (5.5) can sweep thresholds/soft caps without touching production defaults.
fn run_chain_with(near: &[f32], far: &[f32], config: IdentityConfig) -> Replay {
    let len = near.len().max(far.len()) + ms_to_sample(TAIL_PAD_MS) as usize;
    let mut near = near.to_vec();
    let mut far = far.to_vec();
    near.resize(len, 0.0);
    far.resize(len, 0.0);

    // Real engines: the bundled CAM++ embedder and the bundled Silero VAD.
    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/models");
    let embedder = CampplusEmbedder::load(&models.join(EMBEDDING_MODEL))
        .unwrap_or_else(|e| panic!("bundled speaker model must load and self-check: {e}"));
    let identity = SpeakerIdentity::spawn(config, Box::new(embedder));

    let vad_model = models.join(VAD_MODEL);
    let vad_factory: super::side_tap::VadFactory = {
        let vad_model = vad_model.clone();
        Box::new(move || {
            SileroVad::new(&vad_model, VAD_THRESHOLD)
                .ok()
                .map(|v| Box::new(v) as Box<dyn VoiceActivityDetector>)
        })
    };
    // Capacity 0 makes every `send` a barrier: it returns once the worker has
    // taken the frame, i.e. after every earlier frame was fully ingested.
    let (tap_tx, tap_rx) = sync_channel(0);
    let tap = SideTap::spawn(tap_rx, vad_factory);

    let options = SessionOptions {
        endpoint_silence_ms: ENDPOINT_SILENCE_MS,
        chapter_silence_ms: None,
        max_segment_ms: Some(MAX_SEGMENT_MS),
    };
    let segmenter_vad: Box<dyn VoiceActivityDetector> = Box::new(
        SileroVad::new(&vad_model, VAD_THRESHOLD).expect("bundled VAD model must load"),
    );
    let session_id = next_session_id();
    let mut segmenter = TrackSegmenter::new(session_id, TrackId::Mixed, &options, segmenter_vad);

    let step = ms_to_sample(FRAME_MS) as usize;
    let mut pending: VecDeque<ReadySegment> = VecDeque::new();
    let mut out: Vec<AttributedLine> = Vec::new();
    let mut pos = 0usize;
    while pos < len {
        let end = (pos + step).min(len);
        tap_tx
            .send(MixerTapFrame {
                start_sample: pos as u64,
                near: near[pos..end].to_vec(),
                far: far[pos..end].to_vec(),
            })
            .expect("side-tap worker stays alive while feeding");
        let mixed: Vec<f32> = near[pos..end]
            .iter()
            .zip(&far[pos..end])
            .map(|(n, f)| (n + f).clamp(-1.0, 1.0))
            .collect();
        if let Ok(ready) = segmenter.push(&ExternalAudioFrame {
            session_id,
            track_id: TrackId::Mixed,
            capture_start_ms: sample_to_ms(pos as u64),
            sample_rate: SAMPLE_RATE,
            channels: 1,
            pcm: mixed,
        }) {
            pending.extend(ready);
        }
        pos = end;
        // Attribute lines whose post-margin is already inside the tap.
        let fed_ms = sample_to_ms(pos as u64);
        while pending.front().is_some_and(|l| l.end_ms + QUERY_LAG_MS <= fed_ms) {
            let line = pending.pop_front().expect("checked above");
            push_line(&identity, &tap, &line, &mut out);
        }
    }
    pending.extend(segmenter.flush());
    while let Some(line) = pending.pop_front() {
        push_line(&identity, &tap, &line, &mut out);
    }

    drop(tap_tx);
    let result = identity.finish().expect("replay worker must finish");
    for line in &mut out {
        // Score the dominant final piece after candidate confirmation, short
        // line adoption, and the stop-time merge have resolved earlier keys.
        let side = dominant_side(line.near_share.unwrap_or(0.0), line.far_share.unwrap_or(0.0));
        line.label = side.and_then(|s| result.line(s, line.start_ms, line.end_ms));
    }
    Replay {
        lines: out,
        near_clusters: result.side(Side::Near).alive_count(),
        far_clusters: result.side(Side::Far).alive_count(),
    }
}

/// Relays one committed line to the engine and records its label (`None` = no
/// audio evidence: echo-guarded near side, too-short/no neighbour, embedding
/// failure). Chapter-boundary markers carry no audio and are dropped.
fn push_line(
    identity: &SpeakerIdentity,
    tap: &SideTap,
    line: &ReadySegment,
    out: &mut Vec<AttributedLine>,
) {
    if line.chapter_boundary {
        return;
    }
    // No render meters offline: the far share comes from the tap alone, the
    // same fallback the live collector uses.
    let request = line_request(
        tap,
        None,
        &SessionSegment {
            track_id: line.track_id,
            start_ms: line.start_ms,
            end_ms: line.end_ms,
            text: String::new(),
            chapter_title: None,
        },
    );
    let (near_share, far_share) = (request.near_share, request.far_share);
    let label = identity
        .label_line(request)
        .and_then(|ticket| identity.wait_label(ticket, REPLAY_LINE_WAIT));
    out.push(AttributedLine {
        start_ms: line.start_ms,
        end_ms: line.end_ms,
        near_share,
        far_share,
        label,
    });
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Near => "near",
        Side::Far => "far",
    }
}

fn percent(n: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        n as f64 * 100.0 / total as f64
    }
}

fn overlap_ms(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> u64 {
    a_end.min(b_end).saturating_sub(a_start.max(b_start))
}

/// Reference for the dominant piece: the same-side utterance with the most
/// overlap in that piece. `None` when it has no overlapping utterance (padding
/// or faint cross-side bleed) or the line got no label, which is left out of
/// the accuracy denominator.
fn reference_speakers(lines: &[AttributedLine], truth: &GroundTruth) -> Vec<Option<String>> {
    lines
        .iter()
        .map(|line| {
            let label = line.label.as_ref()?;
            let piece = dominant_piece(&label.pieces)?;
            truth
                .utterances
                .iter()
                .filter(|u| u.side == side_name(label.side))
                .filter_map(|u| {
                    let overlap = overlap_ms(piece.start_ms, piece.end_ms, u.start_ms, u.end_ms);
                    (overlap > 0).then_some((overlap, u.speaker.clone()))
                })
                .max_by_key(|(overlap, _)| *overlap)
                .map(|(_, speaker)| speaker)
        })
        .collect()
}

/// Maps each `(side, cluster)` to its most frequent reference speaker, then
/// counts how many referenced lines that mapping gets right. Clusters are
/// scored independently, so an over-split speaker shows up as several clusters
/// sharing a name (which the cluster-count error already penalises).
fn score_lines(lines: &[AttributedLine], reference: &[Option<String>]) -> (usize, usize) {
    let mut votes: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for (line, truth_speaker) in lines.iter().zip(reference) {
        if let (Some(label), Some(speaker)) = (&line.label, truth_speaker) {
            *votes
                .entry(line_key(label))
                .or_default()
                .entry(speaker.clone())
                .or_default() += 1;
        }
    }
    let mapping: HashMap<String, String> = votes
        .iter()
        .filter_map(|(key, speakers)| {
            speakers
                .iter()
                .max_by_key(|(_, count)| **count)
                .map(|(speaker, _)| (key.clone(), speaker.clone()))
        })
        .collect();

    let mut correct = 0usize;
    let mut referenced = 0usize;
    for (line, truth_speaker) in lines.iter().zip(reference) {
        if let (Some(label), Some(speaker)) = (&line.label, truth_speaker) {
            referenced += 1;
            if mapping.get(&line_key(label)) == Some(speaker) {
                correct += 1;
            }
        }
    }
    (correct, referenced)
}

/// Key that keeps the two independent per-side cluster spaces apart.
fn line_key(label: &LineLabel) -> String {
    format!("{}:{}", side_name(label.side), label.cluster_key)
}

/// One embedding per utterance of the given side, keeping its speaker label.
fn embed_utterances(
    samples: &[f32],
    utterances: &[Utterance],
    side: &str,
) -> Vec<(String, Vec<f32>)> {
    let model = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources/models")
        .join(EMBEDDING_MODEL);
    let mut embedder = CampplusEmbedder::load(&model)
        .unwrap_or_else(|e| panic!("bundled speaker model must load and self-check: {e}"));
    let rate = SAMPLE_RATE as usize;
    let mut out = Vec::new();
    for utterance in utterances.iter().filter(|u| u.side == side) {
        let start = (utterance.start_ms as usize * rate / 1000).min(samples.len());
        let end = (utterance.end_ms as usize * rate / 1000).min(samples.len());
        if end <= start {
            continue;
        }
        match embedder.embed(&samples[start..end]) {
            Ok(embedding) => out.push((utterance.speaker.clone(), embedding)),
            Err(e) => eprintln!("utterance embedding failed ({}): {e}", utterance.text),
        }
    }
    out
}

/// Equal-error rate over same/different-speaker cosine scores: sweep the
/// decision threshold (accept the pair when cosine >= threshold) and report the
/// point where the false-accept and false-reject rates cross.
fn equal_error_rate(embeddings: &[(String, Vec<f32>)]) -> Option<(f32, f32)> {
    let mut same = Vec::new();
    let mut diff = Vec::new();
    for i in 0..embeddings.len() {
        for j in (i + 1)..embeddings.len() {
            let cosine = cosine_similarity(&embeddings[i].1, &embeddings[j].1);
            if embeddings[i].0 == embeddings[j].0 {
                same.push(cosine);
            } else {
                diff.push(cosine);
            }
        }
    }
    if same.is_empty() || diff.is_empty() {
        return None;
    }

    let mut thresholds: Vec<f32> = same.iter().chain(&diff).copied().collect();
    thresholds.sort_by(|a, b| a.partial_cmp(b).expect("cosines are finite"));
    let mut best = (f32::MAX, 0.0_f32, 1.0_f32);
    for &threshold in &thresholds {
        let false_accept = diff.iter().filter(|&&c| c >= threshold).count() as f32 / diff.len() as f32;
        let false_reject = same.iter().filter(|&&c| c < threshold).count() as f32 / same.len() as f32;
        let gap = (false_accept - false_reject).abs();
        if gap < best.0 {
            best = (gap, threshold, (false_accept + false_reject) / 2.0);
        }
    }
    Some((best.2, best.1))
}

/// Reads a WAV the replay can trust: 16 kHz mono, as the live tap ring stores
/// it. Any other format is a caller mistake, so fail loudly.
fn read_mono_wav(path: &Path) -> Vec<f32> {
    let mut reader =
        hound::WavReader::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let spec = reader.spec();
    assert_eq!(
        spec.sample_rate,
        SAMPLE_RATE,
        "{}: expected 16 kHz, got {} Hz",
        path.display(),
        spec.sample_rate
    );
    assert_eq!(
        spec.channels,
        1,
        "{}: expected mono, got {} channels",
        path.display(),
        spec.channels
    );
    reader
        .samples::<i16>()
        .map(|s| s.expect("sample decodes") as f32 / i16::MAX as f32)
        .collect()
}
