// Speaker attribution for kiword Listen (FR-4/FR-5, design §3.2).
//
// Speaker names from the UIA observer are trusted verbatim (FR-4: no
// guessing, no voice or LLM inference): every attribution is computed
// purely from the `SpeakerEvent` stream. When a segment has no UIA
// evidence at all it signs as Unknown Speaker (P4); when several remote
// speakers overlap, the Duration Winner rule (P2/P3) picks the single
// longest-overlap name and the segment is flagged overlapping.

use std::collections::BTreeMap;

use crate::adapters::SpeakerEvent;

/// Speaking spans per speaker name, in session-relative milliseconds (P1:
/// the same coordinate system as `TranscribedSegment.start_ms/end_ms`).
#[derive(Debug, Default)]
pub struct SpeakerTimeline {
    spans: BTreeMap<String, Vec<(u64, u64)>>,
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
        for event in events {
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
        Self { spans }
    }

    /// Names that have at least one speaking span.
    pub fn speakers(&self) -> impl Iterator<Item = &str> {
        self.spans.keys().map(String::as_str)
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
    /// Winner's speaker name; `None` means "no UIA evidence" and the caller
    /// must fall back to the Unknown Speaker row (P4).
    pub speaker_name: Option<String>,
    /// True when two or more remote speakers overlap this segment (FR-5).
    pub is_overlapping: bool,
}

/// Resolve who signs the segment `[seg_start, seg_end]` (Duration Winner).
///
/// `speaker_name` is always the speaker with the longest overlap with the
/// segment, single-named even when several speakers overlap: the UIA roster
/// only knows mic state, not who is actually talking, so a joint label would
/// read "Alex & Bob" for everyone with an open mic. `is_overlapping` flags
/// every multi-speaker segment (FR-5) without changing the displayed name.
pub fn attribute_segment(seg_start: u64, seg_end: u64, timeline: &SpeakerTimeline) -> Attribution {
    // Overlap duration per speaker, longest first; the name breaks ties so
    // the outcome is deterministic.
    let mut hits: Vec<(&str, u64)> = timeline
        .speakers()
        .map(|name| (name, timeline.overlap_ms(name, seg_start, seg_end)))
        .filter(|(_, ms)| *ms > 0)
        .collect();
    hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let Some(&(winner, _)) = hits.first() else {
        // FR-5 AC 4: no UIA signal at all -> Unknown Speaker.
        return Attribution {
            speaker_name: None,
            is_overlapping: false,
        };
    };
    Attribution {
        speaker_name: Some(winner.to_string()),
        is_overlapping: hits.len() > 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ts: u64, name: &str, is_speaking: bool) -> SpeakerEvent {
        SpeakerEvent {
            timestamp_ms: ts,
            speaker_name: name.to_string(),
            is_speaking,
            is_self: false,
        }
    }

    // FR-5 AC 1: a single remote speaker signs directly.
    #[test]
    fn single_speaker_gets_direct_attribution() {
        let events = [ev(1000, "Alex", true), ev(6000, "Alex", false)];
        let timeline = SpeakerTimeline::from_events(&events, 10_000);
        let out = attribute_segment(2000, 5000, &timeline);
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
        let out = attribute_segment(0, 5000, &timeline);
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
        let out = attribute_segment(0, 5500, &timeline);
        assert_eq!(out.speaker_name.as_deref(), Some("Alex")); // 4000 vs 3500 ms
        assert!(out.is_overlapping);
    }

    // FR-5 AC 4: no UIA signal at all -> Unknown Speaker fallback.
    #[test]
    fn no_events_fall_back_to_unknown() {
        let timeline = SpeakerTimeline::from_events(&[], 10_000);
        let out = attribute_segment(0, 5000, &timeline);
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
        let out = attribute_segment(2000, 4000, &timeline);
        assert_eq!(out.speaker_name.as_deref(), Some("Alex"));
    }

    // Evidence entirely outside the segment must not attribute it.
    #[test]
    fn evidence_outside_segment_stays_unknown() {
        let events = [ev(0, "Alex", true), ev(1000, "Alex", false)];
        let timeline = SpeakerTimeline::from_events(&events, 10_000);
        let out = attribute_segment(5000, 8000, &timeline);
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
}
