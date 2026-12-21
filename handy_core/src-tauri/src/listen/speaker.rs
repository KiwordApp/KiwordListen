// Speaker attribution for kiword Listen (FR-4/FR-5, design §3.2).
//
// Speaker names from the UIA observer are trusted verbatim (FR-4: no
// guessing, no voice or LLM inference): UIA supplies the names, audio
// decides the side. Per-side voice shares (task 2.4: the side tap for
// the near end, the render-session meters for the far end) classify each
// segment as far-end, near-end, overlapping or no-evidence: the local
// user signs only with real near-end voice, an overlap is flagged and
// takes the louder side's label, and a segment with no voiced side falls
// back to the plain UIA Duration Winner (P2/P3, the local user excluded —
// an open mic tile is never attribution evidence). Segments without any
// name sign as Unknown Speaker (P4).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::adapters::{SpeakerEvent, SpeakerSignal};

/// A tile renews its highlight on each poll. A lost stop event must not name
/// unrelated speech for the rest of a meeting.
pub(super) const HIGHLIGHT_TTL_MS: u64 = 4_000;

/// A segment is far-end speech when the meeting app audibly played for at
/// least this share of it; below it the voice came from the local mic.
pub const FAR_END_SHARE: f64 = 0.5;

/// Stretch the live talker label looks back on, smoothing out the pauses
/// between words.
pub(crate) const LIVE_WINDOW_MS: u64 = 1500;

/// The live label trusts far-end activity only while samples keep arriving.
pub(crate) const LIVE_FRESHNESS: Duration = Duration::from_secs(1);

/// Margin stretched around a row's time range before measuring both
/// sides' voice share: row bounds cut VAD onset and hangover tails.
pub(crate) const SIDE_MARGIN_MS: u64 = 500;

/// Speaking spans per speaker name, in session-relative milliseconds (P1:
/// the same coordinate system as `TranscribedSegment.start_ms/end_ms`).
#[derive(Debug, Default)]
pub struct SpeakerTimeline {
    spans: BTreeMap<String, Vec<(u64, u64)>>,
    highlights: BTreeMap<String, Vec<(u64, u64)>>,
    /// Display name of the local user's own tile, once the observer saw it.
    self_name: Option<String>,
}

impl SpeakerTimeline {
    /// Build the timeline from UIA events. A "speaking" event opens a span
    /// and the matching "stopped" event closes it. UIA only reports state
    /// *changes*, so a speaker still talking at the end of the session has
    /// one dangling open span; such spans are closed at `timeline_end_ms`
    /// (the last known moment, i.e. the newest segment end).
    pub fn from_events(events: &[SpeakerEvent], timeline_end_ms: u64) -> Self {
        let mut spans: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
        let mut open: BTreeMap<String, u64> = BTreeMap::new();
        let mut highlights: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
        let mut self_name = None;
        for event in events {
            if event.is_self {
                self_name = Some(event.speaker_name.clone());
            }
            if event.signal == SpeakerSignal::ActiveSpeaker {
                let spans = highlights.entry(event.speaker_name.clone()).or_default();
                let ts = event.timestamp_ms;
                if event.is_speaking {
                    push_span(spans, ts, ts.saturating_add(HIGHLIGHT_TTL_MS).min(timeline_end_ms));
                } else if let Some((start, end)) = spans.last_mut() {
                    *end = (*end).min(ts.max(*start));
                }
                continue;
            }
            if event.is_speaking {
                // A repeated "speaking" event keeps the original start.
                open.entry(event.speaker_name.clone())
                    .or_insert(event.timestamp_ms);
            } else if let Some(start) = open.remove(&event.speaker_name) {
                // Zero-length spans carry no evidence; a "stopped" without a
                // matching start never reaches this branch.
                if event.timestamp_ms > start {
                    spans
                        .entry(event.speaker_name.clone())
                        .or_default()
                        .push((start, event.timestamp_ms));
                }
            }
        }
        for (name, start) in open {
            if timeline_end_ms > start {
                spans.entry(name).or_default().push((start, timeline_end_ms));
            }
        }
        Self { spans, highlights, self_name }
    }

    /// Only a single highlighted remote covering most of the line can displace
    /// diarization. Keep multi-speaker lines on the normal splitting path.
    pub(super) fn highlighted_remote(&self, start: u64, end: u64) -> Option<&str> {
        let mut hits = self.highlights.iter()
            .filter(|(name, _)| Some(name.as_str()) != self.self_name())
            .map(|(name, spans)| (name, overlap_total(spans, start, end)))
            .filter(|(_, ms)| *ms > 0);
        let (name, ms) = hits.next()?;
        (hits.next().is_none() && ms > end.saturating_sub(start) / 2).then_some(name)
    }

    /// Names that have at least one speaking span.
    pub fn speakers(&self) -> impl Iterator<Item = &str> {
        self.spans.keys().map(String::as_str)
    }

    /// The local user's display name, when their own tile was observed.
    pub fn self_name(&self) -> Option<&str> {
        self.self_name.as_deref()
    }

    /// Every name's speaking spans (a span is a stretch with the mic open).
    pub(crate) fn spans(&self) -> impl Iterator<Item = (&str, &[(u64, u64)])> {
        self.spans.iter().map(|(name, spans)| (name.as_str(), spans.as_slice()))
    }

    /// Total duration of `name`'s speaking spans inside `[start, end]`.
    pub fn overlap_ms(&self, name: &str, start: u64, end: u64) -> u64 {
        self.spans.get(name).map_or(0, |spans| {
            spans
                .iter()
                .map(|(s, e)| end.min(*e).saturating_sub(start.max(*s)))
                .sum()
        })
    }
}

/// Attribution outcome for one transcribed segment (P3/P4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    /// A unique winner's name. Missing or tied evidence uses the Unknown Speaker row.
    pub speaker_name: Option<String>,
    /// True when the two sides overlap this segment or two or more remote
    /// speakers share it (FR-5).
    pub is_overlapping: bool,
}

/// Resolve who signs the segment `[seg_start, seg_end]`.
///
/// `far_end_share` is the share of the margin-stretched segment in which the
/// meeting app audibly played ([`FarEndActivity::share`]); `near_end_share`
/// the same for the gated mic track. The voiced side decides: both sides
/// voiced is an overlap flagged `is_overlapping` and signed by the louder
/// side; only the near end voiced is real local speech signing itself; the
/// far end alone, or nothing voiced at all, falls back to the plain UIA
/// Duration Winner with the local user excluded — an open mic tile is never
/// attribution evidence, and the local user never signs a row without
/// near-end voice.
pub fn attribute_segment(
    seg_start: u64,
    seg_end: u64,
    timeline: &SpeakerTimeline,
    far_end_share: Option<f64>,
    near_end_share: Option<f64>,
) -> Attribution {
    let far = far_end_share.unwrap_or(0.0);
    let near = near_end_share.unwrap_or(0.0);
    let (near_voiced, far_voiced) = (near >= FAR_END_SHARE, far >= FAR_END_SHARE);
    match (near_voiced, far_voiced, timeline.self_name()) {
        // Both sides voiced: an overlap signed by the louder side.
        (true, true, Some(me)) if near >= far => Attribution {
            speaker_name: Some(me.to_string()),
            is_overlapping: true,
        },
        (true, true, _) => {
            let mut attribution =
                duration_winner(seg_start, seg_end, timeline, timeline.self_name());
            attribution.is_overlapping = true;
            attribution
        }
        // Only the near end voiced: real local speech signs the row.
        (true, false, Some(me)) => Attribution {
            speaker_name: Some(me.to_string()),
            is_overlapping: false,
        },
        // Local speech but no self tile: side known, name unknown.
        (true, false, None) => Attribution {
            speaker_name: None,
            is_overlapping: false,
        },
        // Far end only, or nothing voiced at all: the plain Duration Winner
        // over the UIA speaking spans, the local user excluded — without
        // near-end voice an open mic tile is never attribution evidence.
        (_, _, me) => duration_winner(seg_start, seg_end, timeline, me),
    }
}

/// Duration Winner over every speaker except `excluded`.
///
/// Only a unique longest overlap supplies a name. Multiple open mics
/// still flag overlap even when UIA cannot distinguish the speakers.
fn duration_winner(
    seg_start: u64,
    seg_end: u64,
    timeline: &SpeakerTimeline,
    excluded: Option<&str>,
) -> Attribution {
    if let Some(name) = timeline.highlighted_remote(seg_start, seg_end) {
        return Attribution { speaker_name: Some(name.to_owned()), is_overlapping: false };
    }
    let hits = timeline
        .speakers()
        .filter(|name| Some(*name) != excluded)
        .map(|name| (name, timeline.overlap_ms(name, seg_start, seg_end)))
        .filter(|(_, ms)| *ms > 0);
    let mut longest = 0;
    let mut winner = None;
    let mut count = 0;
    for (name, ms) in hits {
        count += 1;
        if ms > longest {
            longest = ms;
            winner = Some(name);
        } else if ms == longest {
            winner = None;
        }
    }
    Attribution {
        speaker_name: winner.map(str::to_owned),
        is_overlapping: count > 1,
    }
}

/// Live talker label for the overlay, under the same rules as
/// [`attribute_segment`] so a caption never names someone other than the
/// persisted row will. `far_end_active` and `near_end_active` are the live
/// voice probes of both sides (the side tap for the mic track, the
/// render-session meters or the tap for the far end): the far end talking
/// names the open remotes, only the near end talking names the local user,
/// and while neither side carries voice the label is empty — an open mic
/// tile is not evidence of who talks, and a muted local user is never named.
pub fn live_speaker(
    unmuted: &[String],
    self_name: Option<&str>,
    far_end_active: Option<bool>,
    near_end_active: Option<bool>,
) -> Option<String> {
    let self_open = self_name.is_some_and(|me| unmuted.iter().any(|name| name == me));
    let self_talking = near_end_active == Some(true) && self_open;
    let remotes = || {
        let mut open = unmuted
            .iter()
            .filter(|name| Some(name.as_str()) != self_name);
        let first = open.next()?;
        open.all(|name| name == first).then(|| first.clone())
    };
    match (self_talking, far_end_active == Some(true)) {
        // The far end talking: the open remotes compete.
        (_, true) => remotes(),
        // Only the near end carries voice: the local user signs live.
        (true, false) => self_name.map(str::to_string),
        // Neither side carries voice: no label.
        (false, false) => None,
    }
}

/// Far-end activity of the meeting app on the session clock (P1): when its
/// render sessions metered audible output. Process loopback cannot hear
/// Teams call audio, but the meters still report it, so this is the one
/// signal of "the remote side is talking" that never captures any audio.
#[derive(Debug, Default)]
pub struct FarEndActivity {
    inner: Mutex<FarEndSpans>,
}

#[derive(Debug, Default)]
struct FarEndSpans {
    /// Stretches the meters were sampled, merged.
    covered: Vec<(u64, u64)>,
    /// Stretches the meeting app audibly played, merged.
    active: Vec<(u64, u64)>,
    /// When the newest sample arrived and the session ms it ended at.
    latest: Option<(Instant, u64)>,
}

impl FarEndActivity {
    /// Record one meter sample covering `[start_ms, end_ms]`.
    pub fn record(&self, start_ms: u64, end_ms: u64, active: bool) {
        let mut spans = self.inner.lock().expect("far-end activity poisoned");
        push_span(&mut spans.covered, start_ms, end_ms);
        if active {
            push_span(&mut spans.active, start_ms, end_ms);
        }
        spans.latest = Some((Instant::now(), end_ms));
    }

    /// Forget all samples: a new session restarts the clock at zero.
    pub fn clear(&self) {
        *self.inner.lock().expect("far-end activity poisoned") = FarEndSpans::default();
    }

    /// Share of `[start, end]` in which the meeting app audibly played, over
    /// the part the meters covered; `None` when they covered less than half.
    pub fn share(&self, start: u64, end: u64) -> Option<f64> {
        let spans = self.inner.lock().expect("far-end activity poisoned");
        share_of(&spans, start, end)
    }

    /// Whether the far end is talking now: the share over the last
    /// `LIVE_WINDOW_MS` of samples, `None` once samples stopped arriving.
    pub fn active_at(&self, now: Instant) -> Option<bool> {
        let spans = self.inner.lock().expect("far-end activity poisoned");
        let (seen, end) = spans.latest?;
        if now.saturating_duration_since(seen) > LIVE_FRESHNESS {
            return None;
        }
        share_of(&spans, end.saturating_sub(LIVE_WINDOW_MS), end).map(|s| s >= FAR_END_SHARE)
    }
}

fn share_of(spans: &FarEndSpans, start: u64, end: u64) -> Option<f64> {
    let covered = overlap_total(&spans.covered, start, end);
    if covered == 0 || covered * 2 < end.saturating_sub(start) {
        return None;
    }
    Some(overlap_total(&spans.active, start, end) as f64 / covered as f64)
}

/// Append `[start, end]` to time-ordered spans, extending the last span when
/// the new one touches it (consecutive meter samples share their boundary).
pub(crate) fn push_span(spans: &mut Vec<(u64, u64)>, start: u64, end: u64) {
    if end <= start {
        return;
    }
    match spans.last_mut() {
        Some(last) if start >= last.0 && start <= last.1 => last.1 = last.1.max(end),
        _ => spans.push((start, end)),
    }
}

pub(crate) fn overlap_total(spans: &[(u64, u64)], start: u64, end: u64) -> u64 {
    spans
        .iter()
        .map(|(s, e)| end.min(*e).saturating_sub(start.max(*s)))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ts: u64, name: &str, is_speaking: bool) -> SpeakerEvent {
        SpeakerEvent {
            signal: SpeakerSignal::Microphone,
            timestamp_ms: ts,
            speaker_name: name.to_string(),
            is_speaking,
            is_self: false,
        }
    }

    #[test]
    fn renewed_highlight_beats_two_open_mics_without_changing_their_spans() {
        let highlight = |ts, name, active| SpeakerEvent {
            signal: SpeakerSignal::ActiveSpeaker, ..ev(ts, name, active)
        };
        let events = [ev(0, "A", true), ev(0, "B", true), highlight(100, "B", true),
            highlight(2100, "B", true), highlight(3000, "B", false), highlight(3000, "A", true)];
        let t = SpeakerTimeline::from_events(&events, 12000);
        assert_eq!(attribute_segment(500, 2500, &t, Some(1.0), None).speaker_name.as_deref(), Some("B"));
        assert_eq!(t.highlighted_remote(2500, 3500), None);
        assert_eq!(t.highlighted_remote(3500, 4500), Some("A"));
        assert_eq!(t.highlighted_remote(7500, 9500), None);
        assert_eq!(t.overlap_ms("B", 0, 12000), 12000);
    }

    // FR-5 AC 1: a single remote speaker signs directly.
    #[test]
    fn single_speaker_gets_direct_attribution() {
        let events = [ev(1000, "Alex", true), ev(6000, "Alex", false)];
        let timeline = SpeakerTimeline::from_events(&events, 10_000);
        let out = attribute_segment(2000, 5000, &timeline, None, None);
        assert_eq!(out.speaker_name.as_deref(), Some("Alex"));
        assert!(!out.is_overlapping);
    }

    // FR-5 AC 2: overlap -> the longest speaker wins and the segment is
    // flagged overlapping, but the name stays single even for near ties.
    #[test]
    fn duration_winner_when_speakers_overlap() {
        let events = [
            ev(0, "Alex", true),
            ev(5000, "Alex", false),
            ev(3000, "Bob", true),
            ev(5000, "Bob", false),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 5000);
        let out = attribute_segment(0, 5000, &timeline, None, None);
        assert_eq!(out.speaker_name.as_deref(), Some("Alex")); // 5000 vs 2000 ms
        assert!(out.is_overlapping);
    }

    // Near-tie overlap: still a single winner (no "Alex & Bob" joint label).
    #[test]
    fn near_tie_overlap_stays_single_named() {
        let events = [
            ev(0, "Alex", true),
            ev(4000, "Alex", false),
            ev(2000, "Bob", true),
            ev(5500, "Bob", false),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 5500);
        let out = attribute_segment(0, 5500, &timeline, None, None);
        assert_eq!(out.speaker_name.as_deref(), Some("Alex")); // 4000 vs 3500 ms
        assert!(out.is_overlapping);
    }

    // FR-5 AC 4: no UIA signal at all -> Unknown Speaker fallback.
    #[test]
    fn no_events_fall_back_to_unknown() {
        let timeline = SpeakerTimeline::from_events(&[], 10_000);
        let out = attribute_segment(0, 5000, &timeline, None, None);
        assert_eq!(out.speaker_name, None);
        assert!(!out.is_overlapping);
    }

    // UIA only reports state changes: a speaker still talking at the end
    // of the session keeps their open span until the timeline end.
    #[test]
    fn open_span_closes_at_timeline_end() {
        let events = [ev(1000, "Alex", true)];
        let timeline = SpeakerTimeline::from_events(&events, 5000);
        assert_eq!(timeline.overlap_ms("Alex", 2000, 4000), 2000);
        let out = attribute_segment(2000, 4000, &timeline, None, None);
        assert_eq!(out.speaker_name.as_deref(), Some("Alex"));
    }

    // Evidence entirely outside the segment must not attribute it.
    #[test]
    fn evidence_outside_segment_stays_unknown() {
        let events = [ev(0, "Alex", true), ev(1000, "Alex", false)];
        let timeline = SpeakerTimeline::from_events(&events, 10_000);
        let out = attribute_segment(5000, 8000, &timeline, None, None);
        assert_eq!(out.speaker_name, None);
    }

    // Repeated "speaking" events keep the first start; a stray "stopped"
    // without a matching start is ignored.
    #[test]
    fn duplicated_and_unmatched_events_are_tolerated() {
        let events = [
            ev(1000, "Alex", true),
            ev(2000, "Alex", true), // repeated: keeps the first start
            ev(3000, "Alex", false),
            ev(500, "Bob", false), // unmatched stop: ignored
        ];
        let timeline = SpeakerTimeline::from_events(&events, 10_000);
        assert_eq!(timeline.overlap_ms("Alex", 0, 10_000), 2000);
        assert_eq!(timeline.overlap_ms("Bob", 0, 10_000), 0);
    }

    fn ev_self(ts: u64, name: &str, is_speaking: bool) -> SpeakerEvent {
        SpeakerEvent {
            is_self: true,
            ..ev(ts, name, is_speaking)
        }
    }

    // Meeting #12 (2026-10-24): the local user and a remote both unmuted
    // while the mic carried the speech. Side evidence identifies the local talker.
    fn both_unmuted() -> SpeakerTimeline {
        let events = [
            ev(0, "David Zhuang", true),
            ev_self(1000, "Kevin Cheng", true),
        ];
        SpeakerTimeline::from_events(&events, 60_000)
    }

    #[test]
    fn local_speech_signs_as_self_while_far_end_is_quiet() {
        let out = attribute_segment(10_000, 20_000, &both_unmuted(), Some(0.0), Some(1.0));
        assert_eq!(out.speaker_name.as_deref(), Some("Kevin Cheng"));
        assert!(!out.is_overlapping);
    }

    #[test]
    fn far_end_speech_goes_to_the_unmuted_remote() {
        let out = attribute_segment(10_000, 20_000, &both_unmuted(), Some(0.8), Some(0.0));
        assert_eq!(out.speaker_name.as_deref(), Some("David Zhuang"));
        assert!(!out.is_overlapping);
    }

    #[test]
    fn far_end_speech_picks_among_remotes_only() {
        let events = [
            ev_self(0, "Kevin Cheng", true),
            ev(0, "Tiege Wang", true),
            ev(12_000, "David Zhuang", true),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        let out = attribute_segment(10_000, 20_000, &timeline, Some(0.9), Some(0.0));
        assert_eq!(out.speaker_name.as_deref(), Some("Tiege Wang")); // 10 s vs 8 s
        assert!(out.is_overlapping);
    }

    #[test]
    fn far_end_speech_without_an_unmuted_remote_stays_unknown() {
        let events = [ev_self(0, "Kevin Cheng", true)];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        let out = attribute_segment(10_000, 20_000, &timeline, Some(0.9), Some(0.0));
        assert_eq!(out.speaker_name, None);
    }

    // Without far-end or near-end evidence the plain UIA Duration Winner
    // applies, the local user excluded.
    #[test]
    fn missing_far_end_evidence_keeps_duration_winner() {
        let out = attribute_segment(10_000, 20_000, &both_unmuted(), None, None);
        assert_eq!(out.speaker_name.as_deref(), Some("David Zhuang"));
        assert!(!out.is_overlapping);
    }

    // Without a self tile local speech has nobody to sign it.
    #[test]
    fn unknown_self_and_equal_remote_durations_leave_the_name_unknown() {
        let events = [ev(0, "David Zhuang", true), ev(1000, "Kevin Cheng", true)];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        let out = attribute_segment(10_000, 20_000, &timeline, Some(0.0), Some(0.0));
        assert_eq!(out.speaker_name, None);
        assert!(out.is_overlapping);
    }

    #[test]
    fn far_end_share_counts_audible_samples_over_covered_time() {
        let far = FarEndActivity::default();
        // 100 ms samples over 0..1000 ms, audible in 300..800.
        for t in (0..1000).step_by(100) {
            far.record(t, t + 100, (300..800).contains(&t));
        }
        assert_eq!(far.share(0, 1000), Some(0.5));
        assert_eq!(far.share(300, 800), Some(1.0));
        assert_eq!(far.share(0, 300), Some(0.0));
        // Mostly outside the sampled stretch: no evidence.
        assert_eq!(far.share(800, 3000), None);
        far.clear();
        assert_eq!(far.share(0, 1000), None);
    }

    #[test]
    fn live_far_end_state_follows_recent_samples() {
        let far = FarEndActivity::default();
        assert_eq!(far.active_at(Instant::now()), None);
        for t in (0..3000).step_by(100) {
            far.record(t, t + 100, t >= 2000);
        }
        assert_eq!(far.active_at(Instant::now()), Some(true));
        // Samples stopped arriving (monitor gone): no evidence.
        assert_eq!(far.active_at(Instant::now() + Duration::from_secs(5)), None);
    }

    #[test]
    fn live_label_follows_the_side_of_the_voice() {
        let unmuted = vec!["David Zhuang".to_string(), "Kevin Cheng".to_string()];
        let me = Some("Kevin Cheng");
        // The far end talking: the open remotes compete.
        assert_eq!(
            live_speaker(&unmuted, me, Some(true), Some(false)).as_deref(),
            Some("David Zhuang")
        );
        // Only the near end carrying voice: the local user signs live.
        assert_eq!(
            live_speaker(&unmuted, me, Some(false), Some(true)).as_deref(),
            Some("Kevin Cheng")
        );
        // Neither side carrying voice: the label is empty — an open mic
        // tile is not evidence of who talks.
        assert_eq!(live_speaker(&unmuted, me, None, None), None);
        // Real tile walk order pushes self first and remotes after: with
        // only near-end voice the label still signs the local user, not
        // the remote who merely never muted.
        let unmuted = vec!["Kevin Cheng".to_string(), "David Zhuang".to_string()];
        assert_eq!(
            live_speaker(&unmuted, me, Some(false), Some(true)).as_deref(),
            Some("Kevin Cheng")
        );
        // Self muted: even near-end voice must not name the local user.
        let unmuted = vec!["David Zhuang".to_string()];
        assert_eq!(live_speaker(&unmuted, me, None, Some(true)), None);
    }
    // Meeting 2026-11-21: the local user was muted (mic open only 1-5 s) while
    // David and Lucy had open mics. A quiet far end must not sign the muted
    // local user: nothing local was captured, so the remotes compete.
    #[test]
    fn muted_local_user_never_signs_a_quiet_far_end_segment() {
        let events = [
            ev(0, "David Zhuang", true),
            ev_self(1000, "Kevin Cheng", true),
            ev_self(5000, "Kevin Cheng", false),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        let out = attribute_segment(10_000, 20_000, &timeline, Some(0.0), Some(0.0));
        assert_eq!(out.speaker_name.as_deref(), Some("David Zhuang"));
    }

    #[test]
    fn muted_local_user_without_an_open_remote_stays_unknown() {
        let events = [
            ev_self(1000, "Kevin Cheng", true),
            ev_self(5000, "Kevin Cheng", false),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        let out = attribute_segment(10_000, 20_000, &timeline, Some(0.0), Some(0.0));
        assert_eq!(out.speaker_name, None);
    }

    // The observer reports a muted self tile on first sight (a zero-length
    // event): the name is known, but there is no open span to sign with.
    #[test]
    fn local_user_muted_from_the_start_never_signs() {
        let events = [
            ev(0, "David Zhuang", true),
            ev_self(0, "Kevin Cheng", false),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        assert_eq!(timeline.self_name(), Some("Kevin Cheng"));
        let out = attribute_segment(10_000, 20_000, &timeline, Some(0.0), Some(0.0));
        assert_eq!(out.speaker_name.as_deref(), Some("David Zhuang"));
    }

    // The observer now reports a silently present remote on first sight (a
    // zero-length "stopped" event): it opens no span, so the Duration Winner
    // over the real spans is unchanged.
    #[test]
    fn muted_remote_first_sighting_does_not_change_attribution() {
        let with_mute = [ev(0, "David Zhuang", true), ev(0, "Lucy Liu", false)];
        let without = [ev(0, "David Zhuang", true)];
        let a = attribute_segment(
            1_000,
            4_000,
            &SpeakerTimeline::from_events(&with_mute, 5_000),
            Some(0.9),
            Some(0.0),
        );
        let b = attribute_segment(
            1_000,
            4_000,
            &SpeakerTimeline::from_events(&without, 5_000),
            Some(0.9),
            Some(0.0),
        );
        assert_eq!(a, b);
        assert_eq!(a.speaker_name.as_deref(), Some("David Zhuang"));
        assert!(!a.is_overlapping);
    }

    // Live label: the same muted local user must not be named while the far
    // end pauses between sentences (caption lines finalise right there):
    // with neither side carrying voice the label is simply empty.
    #[test]
    fn muted_local_user_is_not_the_live_label_while_far_end_is_quiet() {
        let unmuted = vec!["David Zhuang".to_string(), "Lucy Liu".to_string()];
        let me = Some("Kevin Cheng");
        assert_eq!(live_speaker(&unmuted, me, Some(false), Some(false)), None);
        assert_eq!(live_speaker(&[], me, Some(false), Some(false)), None);
    }

    // Tile order provides no evidence when multiple remotes are open.
    #[test]
    fn live_label_ranks_open_remotes_like_the_persisted_winner() {
        let me = Some("Kevin Cheng");
        let events = [
            ev(0, "David Zhuang", true),
            ev(0, "Lucy Liu", true),
            ev_self(0, "Kevin Cheng", false),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 60_000);
        let persisted = attribute_segment(10_000, 20_000, &timeline, Some(0.9), Some(0.0));
        assert_eq!(persisted.speaker_name, None);

        let david_first = vec!["David Zhuang".to_string(), "Lucy Liu".to_string()];
        let lucy_first = vec!["Lucy Liu".to_string(), "David Zhuang".to_string()];
        for unmuted in [&david_first, &lucy_first] {
            assert_eq!(
                live_speaker(unmuted, me, Some(true), Some(false)),
                persisted.speaker_name
            );
        }
        // Local user not identified: the rule covers everyone open.
        assert_eq!(live_speaker(&david_first, None, Some(true), Some(false)), None);
        // Nobody carrying voice: the label is empty.
        assert_eq!(live_speaker(&david_first, None, None, None), None);
    }

    #[test]
    fn three_open_remotes_have_no_unique_winner() {
        let names = ["David", "Kevin", "Lucy"];
        let events = names.map(|name| ev(0, name, true));
        let timeline = SpeakerTimeline::from_events(&events, 5000);
        let out = attribute_segment(0, 5000, &timeline, Some(1.0), None);
        assert_eq!(out.speaker_name, None);
        assert!(out.is_overlapping);
        let open = names.map(str::to_string);
        assert_eq!(live_speaker(&open, None, Some(true), None), None);
        assert_eq!(live_speaker(&open[..1], None, Some(true), None), Some(open[0].clone()));
    }

    // The local user's own speech: muted on first sight, unmuting at 6 s. A
    // quiet far end signs them only from the unmute on; talking over the far
    // end stays with the remote (the tracks are mixed before recognition).
    #[test]
    fn local_speech_signs_as_self_once_the_mic_opens() {
        let events = [
            ev(0, "David Zhuang", true),
            ev_self(0, "Kevin Cheng", false),
            ev_self(6_000, "Kevin Cheng", true),
        ];
        let timeline = SpeakerTimeline::from_events(&events, 30_000);
        let signed = |start, end, far_share, near_share| {
            attribute_segment(start, end, &timeline, Some(far_share), Some(near_share))
                .speaker_name
        };
        assert_eq!(
            signed(1_000, 5_000, 0.0, 0.0).as_deref(),
            Some("David Zhuang")
        );
        assert_eq!(
            signed(8_000, 14_000, 0.0, 1.0).as_deref(),
            Some("Kevin Cheng")
        );
        // Talking over the far end: both sides voiced, the louder far end
        // keeps the row (flagged overlapping).
        assert_eq!(
            signed(8_000, 14_000, 0.9, 0.5).as_deref(),
            Some("David Zhuang")
        );
    }

    // Meeting 2026-11-30: the local user stayed unmuted the whole time with
    // a silent near end while the far end talked in eight bursts separated
    // by eight pauses. The open mic tile used to read as speech and sign
    // every row with the local user; the fixed rule must never sign a row
    // without real near-end voice.
    #[test]
    fn open_mic_with_a_silent_near_end_never_signs_across_far_end_bursts() {
        // Eight far-end bursts of 4 s, each followed by a 4 s pause; the
        // local user opens the mic at 0 s and mutes at 65 s.
        let mut events = vec![ev_self(0, "Kevin Cheng", true)];
        let mut bursts = Vec::new();
        for i in 0..8u64 {
            let start = 2_000 + i * 8_000;
            let end = start + 4_000;
            events.push(ev(start, "David Zhuang", true));
            events.push(ev(end, "David Zhuang", false));
            bursts.push((start, end));
        }
        events.push(ev_self(65_000, "Kevin Cheng", false));
        let timeline = SpeakerTimeline::from_events(&events, 70_000);

        // 1. Segments inside each burst: the far end signs, never the
        //    open-mic local user.
        for &(start, end) in &bursts {
            let out = attribute_segment(start + 500, end - 500, &timeline, Some(0.9), Some(0.0));
            assert_eq!(out.speaker_name.as_deref(), Some("David Zhuang"));
            assert!(!out.is_overlapping);
        }

        // 2. Caption tails landing inside each of the eight pauses: nothing
        //    is voiced on either side, so no one signs — least of all the
        //    local user with the open mic.
        for &(start, end) in &bursts {
            let out = attribute_segment(end + 1_000, end + 3_000, &timeline, Some(0.0), Some(0.0));
            assert_eq!(out.speaker_name, None);
            assert!(!out.is_overlapping);
        }

        // 3. Near-end speech for real: the local user finally signs.
        let out = attribute_segment(7_000, 9_000, &timeline, Some(0.0), Some(1.0));
        assert_eq!(out.speaker_name.as_deref(), Some("Kevin Cheng"));
        assert!(!out.is_overlapping);

        // 4. Interrupting the far end: both sides voiced, the louder near
        //    end takes the name and the row is flagged overlapping.
        let out = attribute_segment(3_000, 5_000, &timeline, Some(0.6), Some(0.7));
        assert_eq!(out.speaker_name.as_deref(), Some("Kevin Cheng"));
        assert!(out.is_overlapping);

        // 5. After the mute: even a transient near sign must not name the
        //    local user; the quiet far end leaves the row to Unknown.
        let out = attribute_segment(66_000, 68_000, &timeline, Some(0.0), Some(0.0));
        assert_eq!(out.speaker_name, None);

        // 6. Live label across the same shape: bursts name the remote,
        //    pauses empty the label, real near speech names self, and a
        //    muted self is never named even with a near sign.
        let unmuted = vec!["David Zhuang".to_string(), "Kevin Cheng".to_string()];
        let me = Some("Kevin Cheng");
        assert_eq!(
            live_speaker(&unmuted, me, Some(true), Some(false)).as_deref(),
            Some("David Zhuang")
        );
        assert_eq!(live_speaker(&unmuted, me, Some(false), Some(false)), None);
        assert_eq!(
            live_speaker(&unmuted, me, Some(false), Some(true)).as_deref(),
            Some("Kevin Cheng")
        );
        let unmuted = vec!["David Zhuang".to_string()];
        assert_eq!(live_speaker(&unmuted, me, Some(false), Some(true)), None);
    }
}
