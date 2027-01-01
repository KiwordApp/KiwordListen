use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use tauri::AppHandle;
use tauri_specta::Event;

use super::{join_segment_texts, ListenTranscriptEvent, MergeState, SessionSegment};
use crate::listen::commands::speakers_changed;
use crate::listen::line_split::split_line_text;
use crate::listen::side_tap::Side;
use crate::listen::storage::{
    bump_meeting_revision, ensure_live_meeting, Cluster, SegmentInput, StorageManager,
};
use crate::listen::voice::identity::{Diarization, LineLabel, SpeakerIdentity};

type Span = (u64, u64);

struct Line {
    segment: SessionSegment,
    input: SegmentInput,
    fallback: Option<String>,
    label: Option<LineLabel>,
    // A late/adopted label replaces the standalone provisional row.
    replace: Option<i64>,
}

#[derive(Default)]
pub(super) struct CollectorRetry {
    pub(super) legacy: Vec<SessionSegment>,
    pub(super) voice: Option<VoiceRows>,
}

pub(super) struct VoiceRows {
    storage: Arc<StorageManager>,
    meeting: i64,
    epoch: i64,
    app: Option<AppHandle>,
    pending: BTreeMap<Span, Line>,
    failed: Vec<Line>,
    rewrites: Vec<(String, String, usize)>,
}

impl VoiceRows {
    pub(super) fn new(storage: Arc<StorageManager>, meeting: i64, epoch: i64, app: Option<AppHandle>) -> Self {
        Self { storage, meeting, epoch, app, pending: BTreeMap::new(), failed: Vec::new(), rewrites: Vec::new() }
    }

    pub(super) fn accept(
        &mut self, segment: SessionSegment, input: SegmentInput, fallback: Option<String>,
        label: Option<LineLabel>, last: &mut Option<MergeState>,
    ) {
        let span = (segment.start_ms, segment.end_ms);
        let mut line = Line { segment, input, fallback, label, replace: None };
        let previous = last.take();
        match self.write(&line, previous.as_ref()) {
            Ok(tail) => {
                line.replace = Some(tail.row_id);
                *last = Some(tail);
            }
            Err(e) => log::warn!("voice segment {span:?} queued for retry: {e:#}"),
        }
        if line.label.is_none() {
            self.pending.insert(span, line);
        } else if last.is_none() {
            self.failed.push(line);
        }
    }

    fn write(&self, line: &Line, previous: Option<&MergeState>) -> Result<MergeState> {
        let unknown = self.storage.unknown_speaker_id();
        // The snapshot's row_speaker_id and wall-clock span must mirror
        // what the write path stores (the cluster's id or None while
        // unnamed, epoch-relative ms), or the correction queue's
        // conditional UPDATE would never match.
        let state = |seg: &SessionSegment, row_id, cluster_key, row_speaker_id, row_start_ms, row_end_ms| MergeState {
            row_id, track_id: seg.track_id, cluster_key, speaker_id: unknown,
            row_speaker_id,
            chapter_title: seg.chapter_title.clone(), start_ms: seg.start_ms,
            end_ms: seg.end_ms, row_start_ms, row_end_ms, text: seg.text.clone(),
        };
        let Some(label) = &line.label else {
            // Never merge a provisional line. Its eventual pieces may have different owners.
            let row = self.storage.append_meeting_segment(self.meeting, &line.input)?;
            let tail = state(&line.segment, row, None, line.input.speaker_id,
                line.input.start_ms, line.input.end_ms);
            self.emit(&tail, line.fallback.clone());
            return Ok(tail);
        };

        let texts = split_line_text(&line.segment.text, line.segment.start_ms, line.segment.end_ms, &label.pieces);
        let rows = self.storage.transaction(|tx| {
            ensure_live_meeting(tx, self.meeting)?;
            let mut rows = Vec::new();
            let mut tail = previous.cloned();
            // A manual merge can happen between consecutive collector writes.
            if let Some(prev) = &mut tail {
                if let Some(key) = &prev.cluster_key {
                    prev.cluster_key = Some(Cluster::lookup(tx, self.meeting, key)?.cluster_key);
                }
            }
            for (i, (piece, text)) in label.pieces.iter().zip(texts).enumerate() {
                let cluster = Cluster::ensure(tx, self.meeting, &piece.cluster_key, piece.display_index)?;
                let seg = SessionSegment {
                    start_ms: piece.start_ms, end_ms: piece.end_ms, text, ..line.segment.clone()
                };
                let input = SegmentInput {
                    start_ms: self.epoch + seg.start_ms as i64, end_ms: self.epoch + seg.end_ms as i64,
                    text: seg.text.clone(), is_overlapping: label.is_overlapping,
                    ..line.input.clone()
                };
                let next = match tail.take() {
                    Some(mut prev) if prev.accepts(&seg, &input, unknown, Some(&cluster.cluster_key)) => {
                        prev.text = join_segment_texts(&[prev.text, seg.text]);
                        prev.end_ms = seg.end_ms;
                        anyhow::ensure!(tx.execute("UPDATE segments SET text=?2, end_ms=?3,
                            is_overlapping=is_overlapping OR ?4, updated_at=?6 WHERE id=?1 AND meeting_id=?5",
                            rusqlite::params![prev.row_id, prev.text, input.end_ms, input.is_overlapping,
                                self.meeting, crate::listen::migrations::now_ms()])? == 1,
                            "segment {} not found", prev.row_id);
                        prev
                    }
                    _ => {
                        let replace = if i == 0 { line.replace } else { None };
                        let row = Cluster::write_segment(tx, self.meeting, &input, Some(&cluster), replace)?;
                        state(&seg, row, Some(cluster.cluster_key), cluster.speaker_id,
                            input.start_ms, input.end_ms)
                    }
                };
                rows.push((next.clone(), cluster.display_name));
                tail = Some(next);
            }
            anyhow::ensure!(!rows.is_empty(), "voice label has no text pieces");
            bump_meeting_revision(tx, self.meeting)?;
            Ok(rows)
        })?;
        for (row, name) in &rows {
            self.emit(row, Some(name.clone()));
        }
        self.changed();
        Ok(rows.into_iter().last().expect("nonempty committed pieces").0)
    }

    fn emit(&self, row: &MergeState, speaker: Option<String>) {
        if let Some(app) = &self.app {
            let _ = ListenTranscriptEvent {
                meeting_id: self.meeting, start_ms: self.epoch + row.start_ms as i64,
                end_ms: self.epoch + row.end_ms as i64, text: row.text.clone(), speaker,
                // Stable row id so corrections address this caption later.
                segment_id: Some(row.row_id),
            }.emit(app);
        }
    }

    fn changed(&self) {
        if let Some(app) = &self.app {
            speakers_changed(app, self.meeting);
        }
    }

    fn rewrite(&mut self) -> Result<()> {
        if !self.rewrites.is_empty() {
            self.storage.rewrite_cluster_keys(self.meeting, &self.rewrites)?;
            self.rewrites.clear();
            self.changed();
        }
        Ok(())
    }

    pub(super) fn collect_rewrites(&mut self, engine: &SpeakerIdentity) {
        self.rewrites.extend(engine.drain_key_rewrites());
        if let Err(e) = self.rewrite() {
            log::warn!("voice cluster rewrite queued for retry: {e:#}");
        }
    }

    pub(super) fn drain(&mut self, engine: &SpeakerIdentity, last: &mut Option<MergeState>) {
        self.collect_rewrites(engine);
        for (ticket, label) in engine.drain_backfills() {
            self.correct(ticket.span, label, last);
        }
        for adoption in engine.drain_adoptions() {
            self.correct((adoption.start_ms, adoption.end_ms), adoption.label, last);
        }
    }

    fn correct(&mut self, span: Span, label: LineLabel, last: &mut Option<MergeState>) {
        if label.side != Side::Far { return; }
        let Some(mut line) = self.pending.remove(&span) else { return };
        line.label = Some(label);
        match self.write(&line, None) {
            Ok(row) => {
                if last.as_ref().is_some_and(|tail| Some(tail.row_id) == line.replace) {
                    *last = Some(row);
                }
            }
            Err(e) => {
                log::warn!("voice backfill {span:?} queued for retry: {e:#}");
                self.failed.push(line);
            }
        }
    }

    pub(super) fn finish(&mut self, diarization: Option<&Diarization>) {
        // Candidate windows may only have acquired their first cluster on a later line.
        for ((start, end), mut line) in std::mem::take(&mut self.pending) {
            line.label = diarization.and_then(|d| d.line(Side::Far, start, end));
            if line.label.is_some() || line.replace.is_none() {
                self.failed.push(line);
            }
        }
        if let Err(e) = self.retry() {
            log::warn!("voice attribution needs a stop-time retry: {e:#}");
        }
    }

    pub(super) fn needs_retry(&self) -> bool {
        !self.failed.is_empty() || !self.rewrites.is_empty()
    }

    pub(super) fn retry(&mut self) -> Result<()> {
        self.rewrite()?;
        let mut error = None;
        for line in std::mem::take(&mut self.failed) {
            if let Err(e) = self.write(&line, None) {
                self.failed.push(line);
                error = Some(e);
            }
        }
        error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::super::TrackId;
    use super::super::paragraph::{ParagraphBreaker, SpeakerKey};
    use super::*;
    use crate::listen::voice::window::LinePiece;

    struct Fixture {
        _dir: tempfile::TempDir,
        storage: Arc<StorageManager>,
        meeting: i64,
        rows: VoiceRows,
        last: Option<MergeState>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(StorageManager::open_at(&dir.path().join("listen.db")).unwrap());
        let meeting = storage.create_active_meeting("meeting", "voice rows", 0).unwrap();
        let rows = VoiceRows::new(Arc::clone(&storage), meeting, 0, None);
        Fixture { _dir: dir, storage, meeting, rows, last: None }
    }

    /// A far-side label made of (start, end, cluster key, display index) pieces.
    fn label(pieces: &[(u64, u64, &str, usize)]) -> LineLabel {
        let pieces: Vec<_> = pieces
            .iter()
            .map(|&(start_ms, end_ms, key, display_index)| LinePiece {
                start_ms, end_ms, cluster_key: key.into(), display_index, confidence: 0.9,
            })
            .collect();
        LineLabel {
            side: Side::Far, cluster_key: pieces[0].cluster_key.clone(),
            display_index: pieces[0].display_index, confidence: 0.9,
            is_overlapping: pieces.len() > 1, pieces,
        }
    }

    fn row(name: &str, text: &str) -> (String, String) {
        (name.into(), text.into())
    }

    impl Fixture {
        fn accept(&mut self, start_ms: u64, end_ms: u64, text: &str, label: Option<LineLabel>) {
            let segment = SessionSegment {
                track_id: TrackId::Loopback, start_ms, end_ms, text: text.into(), chapter_title: None,
            };
            // The collector stamps the UIA/unknown speaker only on lines without a voice label.
            let input = SegmentInput {
                speaker_id: label.is_none().then(|| self.storage.unknown_speaker_id()),
                start_ms: start_ms as i64, end_ms: end_ms as i64, text: text.into(),
                chapter_title: None, is_overlapping: false,
            };
            self.rows.accept(segment, input, None, label, &mut self.last);
        }

        /// (speaker name, text) of every persisted row in timeline order.
        fn persisted(&self) -> Vec<(String, String)> {
            self.storage.get_meeting(self.meeting).unwrap().unwrap().segments.into_iter()
                .map(|s| (s.speaker_name.unwrap(), s.text)).collect()
        }
    }

    #[test]
    fn split_line_persists_one_row_per_piece_with_cluster_names() {
        let mut f = fixture();
        f.accept(0, 8000, "Good morning everyone. Thanks for joining.",
            Some(label(&[(0, 4000, "s0", 1), (4000, 8000, "s1", 2)])));
        assert_eq!(f.persisted(), [row("Speaker 1", "Good morning everyone."), row("Speaker 2", "Thanks for joining.")]);
        let stored = f.storage.get_meeting(f.meeting).unwrap().unwrap().segments;
        assert_eq!([(stored[0].start_ms, stored[0].end_ms), (stored[1].start_ms, stored[1].end_ms)],
            [(0, 4000), (4000, 8000)]);
        assert!(stored.iter().all(|s| s.is_overlapping));
        assert_eq!(f.storage.list_meeting_speakers(f.meeting).unwrap().len(), 2);
        assert_eq!(f.last.as_ref().and_then(|t| t.cluster_key.as_deref()), Some("s1"));
        assert!(!f.rows.needs_retry());
    }

    #[test]
    fn consecutive_lines_of_one_cluster_merge_and_other_clusters_do_not() {
        let mut f = fixture();
        f.accept(0, 3000, "first part", Some(label(&[(0, 3000, "s0", 1)])));
        f.accept(3500, 6000, "second part", Some(label(&[(3500, 6000, "s0", 1)])));
        f.accept(6200, 8000, "other voice", Some(label(&[(6200, 8000, "s1", 2)])));
        f.accept(8200, 9000, "back again", Some(label(&[(8200, 9000, "s0", 1)])));
        assert_eq!(f.persisted(), [
            row("Speaker 1", "first part second part"),
            row("Speaker 2", "other voice"),
            row("Speaker 1", "back again"),
        ]);
    }

    #[test]
    fn late_label_replaces_the_provisional_row_in_place() {
        let mut f = fixture();
        f.accept(0, 3000, "provisional words", None);
        assert_eq!(f.persisted(), [row("Unknown Speaker", "provisional words")]);
        let provisional = f.last.as_ref().unwrap().row_id;
        f.rows.correct((0, 3000), label(&[(0, 3000, "s0", 1)]), &mut f.last);
        assert_eq!(f.persisted(), [row("Speaker 1", "provisional words")]);
        let tail = f.last.as_ref().unwrap();
        assert_eq!((tail.row_id, tail.cluster_key.as_deref()), (provisional, Some("s0")));

        // A split late label keeps its first piece in the provisional row and appends the rest.
        f.accept(4000, 8000, "Hello there. Right then.", None);
        f.rows.correct((4000, 8000), label(&[(4000, 6000, "s0", 1), (6000, 8000, "s1", 2)]), &mut f.last);
        assert_eq!(f.persisted(), [
            row("Speaker 1", "provisional words"),
            row("Speaker 1", "Hello there."),
            row("Speaker 2", "Right then."),
        ]);
    }

    #[test]
    fn unlabelled_lines_stay_provisional_when_no_label_arrives() {
        let mut f = fixture();
        f.accept(0, 3000, "unlabelled", None);
        f.rows.finish(None);
        assert_eq!(f.persisted(), [row("Unknown Speaker", "unlabelled")]);
        assert!(!f.rows.needs_retry());
    }

    #[test]
    fn key_rewrites_merge_clusters_and_in_flight_lines_follow_the_survivor() {
        let mut f = fixture();
        f.accept(0, 3000, "one", Some(label(&[(0, 3000, "s0", 1)])));
        f.accept(4000, 7000, "two", Some(label(&[(4000, 7000, "s1", 2)])));
        assert_eq!(f.storage.list_meeting_speakers(f.meeting).unwrap().len(), 2);
        f.rows.rewrites.push(("s1".into(), "s0".into(), 1));
        f.rows.rewrite().unwrap();
        assert_eq!(f.persisted(), [row("Speaker 1", "one"), row("Speaker 1", "two")]);
        assert_eq!(f.storage.list_meeting_speakers(f.meeting).unwrap().len(), 1);
        assert!(f.rows.rewrites.is_empty());
        // The engine can still label a line already in flight with the merged key; the
        // stale tail is redirected to the survivor, so the line extends the same-speaker row.
        f.accept(8000, 9000, "three", Some(label(&[(8000, 9000, "s1", 2)])));
        assert_eq!(f.persisted(), [row("Speaker 1", "one"), row("Speaker 1", "two three")]);
    }

    #[test]
    fn renaming_a_cluster_applies_to_existing_and_later_rows() {
        let mut f = fixture();
        f.accept(0, 3000, "before", Some(label(&[(0, 3000, "s0", 1)])));
        f.storage.rename_meeting_speaker(f.meeting, "s0", "Ada", None, None).unwrap();
        assert_eq!(f.persisted(), [row("Ada", "before")]);
        f.accept(10000, 12000, "after", Some(label(&[(10000, 12000, "s0", 1)])));
        assert_eq!(f.persisted(), [row("Ada", "before"), row("Ada", "after")]);
        let ada = f.storage.ensure_speaker("Ada").unwrap();
        f.storage.rename_speaker(ada, "Ada Lovelace").unwrap();
        assert_eq!(f.persisted(), [row("Ada Lovelace", "before"), row("Ada Lovelace", "after")]);
    }

    #[test]
    fn failed_voice_writes_are_retried_without_losing_the_line() {
        let mut f = fixture();
        f.storage.conn().execute_batch("CREATE TRIGGER reject_insert BEFORE INSERT ON segments
            BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
        f.accept(0, 3000, "kept words", Some(label(&[(0, 3000, "s0", 1)])));
        assert!(f.persisted().is_empty());
        assert!(f.last.is_none());
        assert!(f.rows.needs_retry());
        assert!(f.rows.retry().is_err());
        assert!(f.rows.needs_retry());
        f.storage.conn().execute_batch("DROP TRIGGER reject_insert").unwrap();
        f.rows.retry().unwrap();
        assert_eq!(f.persisted(), [row("Speaker 1", "kept words")]);
        assert!(!f.rows.needs_retry());
    }

    /// Mirrors the collector's paragraph wiring (session.rs, design decision
    /// 1): a pause/identity close runs before the write so the line starts a
    /// fresh paragraph, and the full-paragraph close runs after the write so
    /// the closing line stays inside the paragraph it fills.
    fn accept_with_breaker(
        f: &mut Fixture, breaker: &mut ParagraphBreaker,
        start_ms: u64, end_ms: u64, text: &str, line_label: Option<LineLabel>,
    ) {
        let key = line_label.as_ref().and_then(|l| l.pieces.last())
            .map(|p| SpeakerKey::Cluster(p.cluster_key.clone()))
            .unwrap_or(SpeakerKey::Unknown);
        if breaker.on_line(Instant::now(), TrackId::Loopback, None, key, start_ms) {
            f.last = None;
        }
        f.accept(start_ms, end_ms, text, line_label);
        if breaker.after_write(text, end_ms) {
            f.last = None;
        }
    }

    #[test]
    fn the_closing_line_merges_but_no_line_extends_a_closed_paragraph() {
        let mut f = fixture();
        let mut b = ParagraphBreaker::new(2);
        accept_with_breaker(&mut f, &mut b, 0, 3000, "first.", Some(label(&[(0, 3000, "s0", 1)])));
        // The second line fills the paragraph (target 2 + sentence end) and
        // still merges into it — the closing line belongs to its paragraph.
        // No space before "second." is the shared join_segment_texts rule
        // (a space only between alphanumeric chars), not a merge bug.
        accept_with_breaker(&mut f, &mut b, 3500, 6000, "second.", Some(label(&[(3500, 6000, "s0", 1)])));
        assert_eq!(f.persisted(), [row("Speaker 1", "first.second.")]);
        // The paragraph is closed: the same speaker's next line starts a
        // fresh row instead of extending it.
        accept_with_breaker(&mut f, &mut b, 6500, 9000, "third.", Some(label(&[(6500, 9000, "s0", 1)])));
        assert_eq!(f.persisted(), [
            row("Speaker 1", "first.second."),
            row("Speaker 1", "third."),
        ]);
        // The fresh paragraph is open again; its tail tracks the new row.
        let tail = f.last.as_ref().unwrap();
        assert_eq!(tail.cluster_key.as_deref(), Some("s0"));
        assert_eq!(tail.text, "third.");
    }

    #[test]
    fn a_speech_pause_starts_a_fresh_row_for_the_same_speaker() {
        let mut f = fixture();
        let mut b = ParagraphBreaker::new(5);
        accept_with_breaker(&mut f, &mut b, 0, 1000, "before the pause.", Some(label(&[(0, 1000, "s0", 1)])));
        // 2.5 s of audio silence closes the paragraph before the write, so
        // the same speaker's next line cannot extend it.
        accept_with_breaker(&mut f, &mut b, 3500, 5000, "after it.", Some(label(&[(3500, 5000, "s0", 1)])));
        assert_eq!(f.persisted(), [
            row("Speaker 1", "before the pause."),
            row("Speaker 1", "after it."),
        ]);
    }

    #[test]
    fn a_failed_line_retries_fresh_and_never_merges_into_later_rows() {
        let mut f = fixture();
        let mut b = ParagraphBreaker::new(5);
        f.storage.conn().execute_batch("CREATE TRIGGER reject_insert BEFORE INSERT ON segments
            BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
        accept_with_breaker(&mut f, &mut b, 0, 3000, "kept words", Some(label(&[(0, 3000, "s0", 1)])));
        assert!(f.persisted().is_empty());
        assert!(f.last.is_none());
        // The failed write leaves no tail, so the same speaker's next line
        // starts a fresh row instead of extending the lost one.
        f.storage.conn().execute_batch("DROP TRIGGER reject_insert").unwrap();
        accept_with_breaker(&mut f, &mut b, 3500, 6000, "later words", Some(label(&[(3500, 6000, "s0", 1)])));
        assert_eq!(f.persisted(), [row("Speaker 1", "later words")]);
        // The stop-time retry persists the failed line as its own row.
        f.rows.retry().unwrap();
        assert_eq!(f.persisted(), [
            row("Speaker 1", "kept words"),
            row("Speaker 1", "later words"),
        ]);
        assert!(!f.rows.needs_retry());
    }

    #[test]
    fn late_attribution_after_a_close_replaces_rows_without_reopening() {
        let mut f = fixture();
        let mut b = ParagraphBreaker::new(1);
        // Provisional lines never merge (unknown never aggregates); the
        // sentence end closes the paragraph with the second line.
        accept_with_breaker(&mut f, &mut b, 0, 3000, "held words", None);
        accept_with_breaker(&mut f, &mut b, 3500, 6000, "more words.", None);
        assert_eq!(f.persisted(), [
            row("Unknown Speaker", "held words"),
            row("Unknown Speaker", "more words."),
        ]);
        // Both labels arrive out of order, after the close; each replaces
        // its provisional row in place.
        f.rows.correct((3500, 6000), label(&[(3500, 6000, "s0", 1)]), &mut f.last);
        f.rows.correct((0, 3000), label(&[(0, 3000, "s0", 1)]), &mut f.last);
        assert_eq!(f.persisted(), [
            row("Speaker 1", "held words"),
            row("Speaker 1", "more words."),
        ]);
        // The corrections do not resurrect the closed paragraph: the same
        // speaker's next line starts a fresh row instead of merging into the
        // corrected tail, and the closed tail stays cleared.
        accept_with_breaker(&mut f, &mut b, 6500, 8000, "after close.", Some(label(&[(6500, 8000, "s0", 1)])));
        assert_eq!(f.persisted(), [
            row("Speaker 1", "held words"),
            row("Speaker 1", "more words."),
            row("Speaker 1", "after close."),
        ]);
        assert!(f.last.is_none());
    }
}
