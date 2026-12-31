//! Semantic paragraph breaker for the live collector (design decision 1 of
//! add-listen-paragraph-correction). While correction is enabled the collector
//! closes its merged row on paragraph boundaries so the correction pipeline
//! receives paragraph-sized units: once the target line count is reached a
//! sentence end closes the paragraph, and a speech pause, the hard line cap,
//! the wall-clock deadline or a speaker/track/chapter switch forces one. Both
//! attribution paths run through the same breaker, and closing clears the
//! collector's merge state (`last = None`) — the plain path then starts a
//! fresh row and the voiceprint path stops extending the previous one,
//! so a closed paragraph never grows again.

use std::time::{Duration, Instant};

use crate::audio_toolkit::audio::TrackId;
use crate::listen::caption_lines::sentence_end;

/// Speech pause (on the audio timeline) that closes the open paragraph.
/// Measured between segment timestamps, so recognizer latency never counts
/// as silence (design decision 1).
const PAUSE_MS: u64 = 2000;

/// Hard line cap for one open paragraph, even without sentence-ending
/// punctuation.
const MAX_LINES: usize = 8;

/// Wall-clock deadline for an open paragraph, started when its first
/// finalized line arrives (design decision 1). Checked on the collector's
/// tick, so it may fire one tick late.
const DEADLINE: Duration = Duration::from_secs(10);

/// Speaker identity of the open paragraph. A voiceprint line is identified
/// by its tail cluster key (the row a continuation would extend), a plain
/// line by its attributed speaker. The unknown UIA speaker never aggregates,
/// mirroring `MergeState::accepts`.
#[derive(Clone)]
pub(super) enum SpeakerKey {
    Cluster(String),
    Uia(i64),
    /// Never equal to anything, including another `Unknown`.
    Unknown,
}

impl PartialEq for SpeakerKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Cluster(a), Self::Cluster(b)) => a == b,
            (Self::Uia(a), Self::Uia(b)) => a == b,
            // Unknown never merges, not even with another unknown line —
            // mirroring `MergeState::accepts` excluding unknown speakers.
            _ => false,
        }
    }
}

/// Track + speaker + chapter identity of the open paragraph; any change
/// closes it — the same non-mergeable conditions the merge already applies.
#[derive(Clone, PartialEq)]
struct SegmentIdentity {
    track_id: TrackId,
    speaker: SpeakerKey,
    chapter_title: Option<String>,
}

/// Paragraph boundary state shared by both attribution paths. Every method
/// takes `Instant::now()` from the caller so tests can drive a controlled
/// clock.
pub(super) struct ParagraphBreaker {
    /// Target line count (`listen_correction_batch_lines`): once this many
    /// lines are open, a line ending in sentence punctuation closes the
    /// paragraph.
    batch_lines: usize,
    /// Finalized lines written into the open paragraph so far.
    lines: usize,
    /// Identity the open paragraph belongs to (set with its first line).
    identity: Option<SegmentIdentity>,
    /// Audio-timeline end of the open paragraph's last line, for the pause
    /// check.
    last_end_ms: u64,
    /// When the open paragraph's first finalized line arrived — the deadline
    /// anchor. `None` while no paragraph is open.
    open_since: Option<Instant>,
}

impl ParagraphBreaker {
    pub(super) fn new(batch_lines: usize) -> Self {
        Self {
            batch_lines: batch_lines.max(1),
            lines: 0,
            identity: None,
            last_end_ms: 0,
            open_since: None,
        }
    }

    /// Called before a finalized line is written. Returns true when the open
    /// paragraph must close first (2 s speech pause, or a speaker/track/
    /// chapter switch): the caller clears its merge state so the line starts
    /// a fresh row. Also anchors the deadline for a newly opened paragraph.
    pub(super) fn on_line(
        &mut self,
        now: Instant,
        track_id: TrackId,
        chapter_title: Option<&str>,
        speaker: SpeakerKey,
        start_ms: u64,
    ) -> bool {
        let identity = SegmentIdentity {
            track_id,
            speaker,
            chapter_title: chapter_title.map(str::to_string),
        };
        let brk = self.lines > 0
            && (start_ms.saturating_sub(self.last_end_ms) >= PAUSE_MS
                || self.identity.as_ref() != Some(&identity));
        if brk {
            self.close();
        }
        if self.lines == 0 {
            // First finalized line of a paragraph starts its deadline.
            self.identity = Some(identity);
            self.open_since = Some(now);
        }
        brk
    }

    /// Called after the line was written into the open paragraph (so the
    /// line itself belongs to the paragraph it closes). Returns true when
    /// the paragraph closes now: the hard line cap, or the target line count
    /// reached on a sentence end.
    pub(super) fn after_write(&mut self, text: &str, end_ms: u64) -> bool {
        self.lines += 1;
        self.last_end_ms = end_ms;
        if self.lines >= MAX_LINES
            || (self.lines >= self.batch_lines && sentence_end(text).is_some())
        {
            self.close();
            return true;
        }
        false
    }

    /// Deadline check, run on the collector's tick: true when the open
    /// paragraph's 10 s are up, closing it. With no paragraph open (already
    /// closed by `after_write` or a previous check) this never fires, so the
    /// tick and the last line racing only close once.
    pub(super) fn close_overdue(&mut self, now: Instant) -> bool {
        let overdue = self.open_since.is_some_and(|t| now.duration_since(t) >= DEADLINE);
        if overdue {
            self.close();
        }
        overdue
    }

    /// Drops the open paragraph; the caller clears its merge state in step.
    fn close(&mut self) {
        self.lines = 0;
        self.identity = None;
        self.last_end_ms = 0;
        self.open_since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn breaker() -> ParagraphBreaker {
        ParagraphBreaker::new(5)
    }

    /// A line arrives (audio timeline `[start_ms, end_ms]`) and is written
    /// into the open paragraph; true when the paragraph closed with it.
    fn line(b: &mut ParagraphBreaker, now: Instant, start_ms: u64, end_ms: u64, text: &str) -> bool {
        let before = b.on_line(now, TrackId::Mixed, None, SpeakerKey::Uia(1), start_ms);
        let after = b.after_write(text, end_ms);
        before || after
    }

    #[test]
    fn the_target_closes_on_the_first_sentence_end_after_it() {
        let mut b = breaker();
        let t = Instant::now();
        // Sentence ends before the target keep the paragraph open.
        assert!(!line(&mut b, t, 0, 1000, "first."));
        assert!(!line(&mut b, t, 1000, 2000, "second."));
        assert!(!line(&mut b, t, 2000, 3000, "third."));
        assert!(!line(&mut b, t, 3000, 4000, "fourth."));
        // The target line closes the paragraph on its own sentence end.
        assert!(line(&mut b, t, 4000, 5000, "fifth."));
    }

    #[test]
    fn the_target_without_a_sentence_end_stays_open_until_the_cap() {
        let mut b = breaker();
        let t = Instant::now();
        for n in 0..7 {
            assert!(!line(&mut b, t, n * 1000, n * 1000 + 500, "no stop here"));
        }
        // The 8th line hits the cap even without punctuation.
        assert!(line(&mut b, t, 7000, 7500, "still nothing"));
    }

    #[test]
    fn a_two_second_speech_pause_closes_and_restarts_the_count() {
        let mut b = breaker();
        let t = Instant::now();
        assert!(!line(&mut b, t, 0, 1000, "one."));
        assert!(!line(&mut b, t, 1000, 2000, "two."));
        // 2 s of audio silence: the next line opens a fresh paragraph.
        assert!(line(&mut b, t, 4000, 5000, "after the pause."));
        // The count restarted; the 5th line of the new paragraph closes it.
        assert!(!line(&mut b, t, 5000, 5500, "again one."));
        assert!(!line(&mut b, t, 5500, 6000, "again two."));
        assert!(!line(&mut b, t, 6000, 6500, "again three."));
        assert!(line(&mut b, t, 6500, 7000, "again four."));
    }

    #[test]
    fn a_speaker_switch_closes_mid_paragraph() {
        let mut b = breaker();
        let t = Instant::now();
        assert!(!line(&mut b, t, 0, 1000, "from speaker one."));
        assert!(b.on_line(t, TrackId::Mixed, None, SpeakerKey::Uia(2), 1100));
        b.after_write("from speaker two.", 2000);
    }

    #[test]
    fn a_chapter_or_track_switch_closes_mid_paragraph() {
        let mut b = breaker();
        let t = Instant::now();
        assert!(!line(&mut b, t, 0, 1000, "before the chapter."));
        assert!(b.on_line(t, TrackId::Mixed, Some("Agenda"), SpeakerKey::Uia(1), 1100));
        b.after_write("first line of the chapter.", 2000);
        assert!(b.on_line(t, TrackId::Loopback, Some("Agenda"), SpeakerKey::Uia(1), 2100));
    }

    #[test]
    fn an_unknown_speaker_line_never_aggregates() {
        let mut b = breaker();
        let t = Instant::now();
        assert!(!line(&mut b, t, 0, 1000, "unknown words"));
        // An unknown line closes the attributed paragraph mid-stream...
        assert!(b.on_line(t, TrackId::Mixed, None, SpeakerKey::Unknown, 1100));
        b.after_write("more unknown words", 2000);
        // ...and another unknown line does too: unknowns never aggregate,
        // not even with each other.
        assert!(b.on_line(t, TrackId::Mixed, None, SpeakerKey::Unknown, 2100));
    }

    #[test]
    fn the_deadline_closes_an_open_paragraph_from_its_first_line() {
        let mut b = breaker();
        let t0 = Instant::now();
        assert!(!line(&mut b, t0, 0, 1000, "slow dictation"));
        // Just before the deadline the tick keeps the paragraph open.
        assert!(!b.close_overdue(t0 + DEADLINE - Duration::from_millis(1)));
        // At the deadline it closes, even without punctuation.
        assert!(b.close_overdue(t0 + DEADLINE));
        // Repeated checks never close again (nothing is open).
        assert!(!b.close_overdue(t0 + DEADLINE + Duration::from_secs(60)));
    }

    #[test]
    fn the_tick_and_the_last_line_racing_only_close_once() {
        let mut b = breaker();
        let t0 = Instant::now();
        for n in 0..7u64 {
            assert!(!line(&mut b, t0, n * 1000, n * 1000 + 500, "filler"));
        }
        // The 8th line closes via the cap; the deadline tick racing with it
        // finds nothing left to close — the paragraph closed exactly once.
        assert!(line(&mut b, t0, 7000, 7500, "eighth"));
        assert!(!b.close_overdue(t0 + DEADLINE));
        // A paragraph opened afterwards gets its own fresh deadline.
        assert!(!b.on_line(t0 + DEADLINE, TrackId::Mixed, None, SpeakerKey::Uia(1), 8000));
        assert!(!b.close_overdue(t0 + DEADLINE + Duration::from_secs(9)));
        assert!(b.close_overdue(t0 + DEADLINE + Duration::from_secs(10)));
    }
}
