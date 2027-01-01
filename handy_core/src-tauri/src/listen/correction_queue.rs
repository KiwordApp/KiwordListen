// kiword Listen semantic paragraph correction (add-listen-paragraph-correction),
// task 3.4: the bounded background queue.
//
// Sealed paragraphs leave the transcript path through a bounded channel: the
// collector never waits on a model, so captions keep flowing while one
// thinks, and a full queue sheds the paragraph instead of the captions
// (design decision 4). One queue lives per meeting. The backend sets the
// concurrency — agent CLIs correct one paragraph at a time, BYOK caps at
// two in-flight turns — and every turn is wrapped in a timeout so a wedged
// backend cannot hold a worker forever.
//
// Cancellation (meeting deleted, session cancelled) drops queued work and
// abandons the in-flight turn. State safety never relies on timing: the
// commit goes through the conditional UPDATE, so a late result can only
// land while the row still matches the sealed snapshot; anything else is
// discarded (spec: 迟到结果只能更新仍匹配的封存段落).

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use log::debug;
use tauri::AppHandle;
use tauri_specta::Event;
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};

use crate::settings::{get_settings, ListenCorrectionBackend};

use super::correction::{run_agent_correction, run_byok_correction, CorrectionOutcome};
use super::storage::StorageManager;
use super::session::ListenSegmentUpdated;

/// One sealed paragraph waiting for correction: the full merge-state
/// snapshot needed both to prompt the backend (`text`) and to commit
/// conditionally later (row identity plus the expected current text).
/// `speaker_id` mirrors the stored row exactly — `None` when the row
/// belongs to an unnamed speaker cluster — and `start_ms`/`end_ms` are
/// the row's stored wall-clock ms (not the session-relative merge span),
/// so the conditional UPDATE can match the row as it is on disk.
pub struct SealedParagraph {
    pub row_id: i64,
    pub speaker_id: Option<i64>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// One correction turn against the configured backend. Injected so the
/// queue mechanics (worker count, overload, timeout, cancellation) are
/// testable without a real CLI or provider.
pub type TurnFn = Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, CorrectionOutcome> + Send + Sync>;

/// Queue depth. Generous enough to absorb a burst of paragraph closes at
/// one speaker switch, small enough that a full queue really means the
/// backend is falling behind (design decision 4: shed the paragraph, keep
/// the text).
const QUEUE_CAPACITY: usize = 8;

/// Whole-turn budget enforced by the queue on top of the adapters. The CLIs
/// already bound their own round trip at the same value; this also covers
/// the BYOK path, whose HTTP client has no request-level timeout.
const TURN_TIMEOUT: Duration = Duration::from_secs(120);

/// A handle to the per-meeting background correction queue. The collector
/// holds one clone per paragraph-boundary site; dropping the last handle
/// closes the channel and the workers retire once the backlog is drained —
/// recording stop never waits for a model (spec 会话收尾).
#[derive(Clone)]
pub struct CorrectionQueue {
    tx: mpsc::Sender<SealedParagraph>,
    cancel: watch::Sender<bool>,
}

impl CorrectionQueue {
    /// Spawn the queue for one meeting. The backend decides the worker
    /// count: agent CLIs run serially, BYOK caps at two in-flight turns
    /// (design decision 4).
    pub fn spawn(
        app: Option<AppHandle>,
        storage: Arc<StorageManager>,
        meeting_id: i64,
        backend: ListenCorrectionBackend,
    ) -> Self {
        let workers = match backend {
            ListenCorrectionBackend::Agent => 1,
            ListenCorrectionBackend::Byok => 2,
        };
        let turn: TurnFn = {
            let app = app.clone();
            Arc::new(move |lines| {
                let app = app.clone();
                Box::pin(async move {
                    let Some(app) = app else {
                        // No app handle: no settings access and no event
                        // channel, so there is nothing this turn can do.
                        return CorrectionOutcome::KeepCurrent;
                    };
                    // Re-read per turn so template, dictionary and backend
                    // edits take effect on the next paragraph (task 1.2).
                    let settings = get_settings(&app);
                    match settings.listen_correction_backend {
                        ListenCorrectionBackend::Byok => {
                            run_byok_correction(&settings, &lines).await
                        }
                        ListenCorrectionBackend::Agent => {
                            run_agent_correction(&settings, &lines).await
                        }
                    }
                })
            })
        };
        Self::spawn_with(app, storage, meeting_id, workers, turn, TURN_TIMEOUT)
    }

    /// The mechanics of [`Self::spawn`] with every knob exposed for tests.
    pub(crate) fn spawn_with(
        app: Option<AppHandle>,
        storage: Arc<StorageManager>,
        meeting_id: i64,
        workers: usize,
        turn: TurnFn,
        turn_timeout: Duration,
    ) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE_CAPACITY);
        let (cancel, cancel_rx) = watch::channel(false);
        // The workers share one receiver: each job goes to exactly one of
        // them, which is what caps the in-flight turns at `workers`.
        let rx = Arc::new(AsyncMutex::new(rx));
        for _ in 0..workers {
            tokio::spawn(run_worker(
                Arc::clone(&rx),
                cancel_rx.clone(),
                app.clone(),
                Arc::clone(&storage),
                meeting_id,
                Arc::clone(&turn),
                turn_timeout,
            ));
        }
        Self { tx, cancel }
    }

    /// Hand one sealed paragraph to the background queue. Returns whether
    /// it was accepted; a full or cancelled queue rejects and the stored
    /// text stays as transcribed (the collector ignores this and moves on).
    pub fn enqueue(&self, paragraph: SealedParagraph) -> bool {
        if *self.cancel.borrow() {
            return false;
        }
        match self.tx.try_send(paragraph) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                debug!("correction queue full; keeping the current text for this paragraph");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Invalidate the whole queue (meeting deleted, session cancelled):
    /// queued paragraphs are dropped and the in-flight turn is abandoned at
    /// its next cancellation checkpoint. Any result that still slips through
    /// is stopped by the conditional UPDATE, not by timing.
    pub fn cancel(&self) {
        let _ = self.cancel.send(true);
    }
}

/// Resolves only when an explicit cancellation flag is observed. A closed
/// channel — the queue owner dropped the queue after a normal stop — ends
/// `changed()` with an error, which is teardown, not cancellation: park
/// forever so the surrounding `select!` keeps waiting on the job channel
/// or the running turn and the backlog drains as designed.
async fn explicit_cancellation(cancel: &mut watch::Receiver<bool>) {
    loop {
        match cancel.changed().await {
            Ok(()) if *cancel.borrow_and_update() => return,
            Ok(()) => continue,
            Err(_) => std::future::pending::<()>().await,
        }
    }
}

/// Worker loop: take one sealed paragraph at a time (so `workers` caps the
/// in-flight turns), run the correction turn under the queue timeout, and
/// commit through the conditional UPDATE. `KeepCurrent`, timeouts and
/// update races are all silent no-ops on the stored text — the paragraph
/// keeps what was transcribed.
async fn run_worker(
    rx: Arc<AsyncMutex<mpsc::Receiver<SealedParagraph>>>,
    mut cancel: watch::Receiver<bool>,
    app: Option<AppHandle>,
    storage: Arc<StorageManager>,
    meeting_id: i64,
    turn: TurnFn,
    turn_timeout: Duration,
) {
    // Consume the current flag so only a cancellation from now on stops
    // this worker.
    if *cancel.borrow_and_update() {
        return;
    }
    loop {
        // Hold the receiver lock across the select: a job is handed to
        // exactly one worker even while the cancellation race is decided.
        let job = {
            let mut rx = rx.lock().await;
            tokio::select! {
                job = rx.recv() => job,
                // Explicitly cancelled while waiting for work: retire
                // instead of picking up more paragraphs. A closed channel
                // (teardown) never resolves this arm, so the backlog is
                // still drained through `recv` above.
                _ = explicit_cancellation(&mut cancel) => return,
            }
        };
        let Some(job) = job else {
            // Sender dropped (session ended): the backlog is drained and
            // the queue retires. Stop never waits for a model.
            return;
        };
        if *cancel.borrow_and_update() {
            return;
        }
        let lines = vec![job.text.clone()];
        let outcome = tokio::select! {
            outcome = tokio::time::timeout(turn_timeout, (turn)(lines)) => outcome,
            // Explicitly cancelled mid-turn: abandon the request. Dropping
            // the future tears down the HTTP call or the CLI child process.
            // A dropped watch sender (normal teardown after stop) is not a
            // cancellation: the arm never resolves and the turn runs to
            // completion so its result still lands.
            _ = explicit_cancellation(&mut cancel) => {
                debug!("correction cancelled mid-turn; segment {} keeps its text", job.row_id);
                return;
            }
        };
        let corrected = match outcome {
            Ok(CorrectionOutcome::Corrected(text)) => text,
            Ok(CorrectionOutcome::KeepCurrent) => continue,
            Err(_) => {
                debug!(
                    "correction turn timed out after {turn_timeout:?}; segment {} keeps its text",
                    job.row_id
                );
                continue;
            }
        };
        match storage.apply_meeting_segment_correction(
            meeting_id,
            job.row_id,
            job.start_ms as i64,
            job.end_ms as i64,
            job.speaker_id,
            &job.text,
            &corrected,
        ) {
            Ok(true) => {
                // Commit first, notify second (design decision 2): the
                // database is the source of truth, the event is a
                // best-effort push of the final stored text.
                if let Some(app) = &app {
                    let _ = ListenSegmentUpdated {
                        meeting_id,
                        segment_id: job.row_id,
                        text: corrected,
                    }
                    .emit(app);
                }
            }
            Ok(false) => debug!(
                "correction for segment {} landed on changed state and was discarded",
                job.row_id
            ),
            Err(e) => log::warn!("correction apply failed for segment {}: {e:#}", job.row_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::storage::SegmentInput;

    fn test_storage(dir: &Path) -> Arc<StorageManager> {
        Arc::new(StorageManager::open_at(&dir.join("listen.db")).unwrap())
    }

    fn sealed(text: &str) -> SealedParagraph {
        SealedParagraph {
            row_id: 1,
            speaker_id: Some(1),
            start_ms: 0,
            end_ms: 1,
            text: text.to_string(),
        }
    }

    /// What the workers did: attempts, completions, observed concurrency.
    #[derive(Default)]
    struct TurnSpy {
        attempted: Arc<AtomicUsize>,
        completed: Arc<AtomicUsize>,
        in_flight: Arc<AtomicUsize>,
        max_concurrent: Arc<AtomicUsize>,
    }

    impl TurnSpy {
        /// A turn that tracks its lifecycle and sleeps for `delay`.
        fn turn(self: &Arc<Self>, delay: Duration) -> TurnFn {
            let spy = Arc::clone(self);
            Arc::new(move |_lines| {
                let spy = Arc::clone(&spy);
                Box::pin(async move {
                    spy.attempted.fetch_add(1, Ordering::SeqCst);
                    let now = spy.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    spy.max_concurrent.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(delay).await;
                    spy.in_flight.fetch_sub(1, Ordering::SeqCst);
                    spy.completed.fetch_add(1, Ordering::SeqCst);
                    CorrectionOutcome::KeepCurrent
                })
            })
        }
    }

    /// Poll until `target` completions or panic after ~2 s.
    async fn await_completions(spy: &TurnSpy, target: usize) {
        for _ in 0..80 {
            if spy.completed.load(Ordering::SeqCst) >= target {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "only {} of {} turns completed",
            spy.completed.load(Ordering::SeqCst),
            target
        );
    }

    /// Poll until `target` attempts or panic after ~2 s.
    async fn await_attempts(spy: &TurnSpy, target: usize) {
        for _ in 0..80 {
            if spy.attempted.load(Ordering::SeqCst) >= target {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "only {} of {} turns attempted",
            spy.attempted.load(Ordering::SeqCst),
            target
        );
    }

    #[tokio::test]
    async fn agent_backend_runs_one_turn_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let spy = Arc::new(TurnSpy::default());
        let queue = CorrectionQueue::spawn_with(
            None,
            test_storage(dir.path()),
            1,
            1,
            spy.turn(Duration::from_millis(30)),
            Duration::from_secs(5),
        );
        for i in 0..4 {
            assert!(queue.enqueue(sealed(&format!("p{i}"))));
        }
        await_completions(&spy, 4).await;
        assert_eq!(spy.max_concurrent.load(Ordering::SeqCst), 1);
        queue.cancel();
    }

    #[tokio::test]
    async fn byok_backend_caps_in_flight_turns_at_two() {
        let dir = tempfile::tempdir().unwrap();
        let spy = Arc::new(TurnSpy::default());
        let queue = CorrectionQueue::spawn_with(
            None,
            test_storage(dir.path()),
            1,
            2,
            spy.turn(Duration::from_millis(50)),
            Duration::from_secs(5),
        );
        for i in 0..4 {
            assert!(queue.enqueue(sealed(&format!("p{i}"))));
        }
        await_completions(&spy, 4).await;
        let max = spy.max_concurrent.load(Ordering::SeqCst);
        assert!(max >= 2, "two workers should overlap: max {max}");
        assert!(max <= 2, "concurrency cap exceeded: max {max}");
        queue.cancel();
    }

    #[tokio::test]
    async fn a_full_queue_skips_the_paragraph() {
        let dir = tempfile::tempdir().unwrap();
        let spy = Arc::new(TurnSpy::default());
        let queue = CorrectionQueue::spawn_with(
            None,
            test_storage(dir.path()),
            1,
            1,
            // Park the worker on a long turn so the channel state is
            // deterministic: one job in flight, `QUEUE_CAPACITY` queued.
            spy.turn(Duration::from_secs(2)),
            Duration::from_secs(30),
        );
        assert!(queue.enqueue(sealed("in-flight")));
        await_attempts(&spy, 1).await;
        for i in 0..QUEUE_CAPACITY {
            assert!(queue.enqueue(sealed(&format!("p{i}"))));
        }
        // Capacity reached: the next paragraph is shed and keeps its text.
        assert!(!queue.enqueue(sealed("shed")));
        queue.cancel();
    }

    #[tokio::test]
    async fn a_slow_turn_is_abandoned_at_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let spy = Arc::new(TurnSpy::default());
        let queue = CorrectionQueue::spawn_with(
            None,
            test_storage(dir.path()),
            1,
            1,
            spy.turn(Duration::from_secs(2)),
            Duration::from_millis(50),
        );
        for i in 0..2 {
            assert!(queue.enqueue(sealed(&format!("p{i}"))));
        }
        // The queue timeout lets go of both turns, and the worker moves on
        // to the next paragraph instead of waiting out the backend.
        await_attempts(&spy, 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(spy.completed.load(Ordering::SeqCst), 0);
        queue.cancel();
    }

    #[tokio::test]
    async fn cancel_drops_queued_work_and_abandons_the_running_turn() {
        let dir = tempfile::tempdir().unwrap();
        let spy = Arc::new(TurnSpy::default());
        let queue = CorrectionQueue::spawn_with(
            None,
            test_storage(dir.path()),
            1,
            1,
            spy.turn(Duration::from_secs(2)),
            Duration::from_secs(30),
        );
        for i in 0..3 {
            assert!(queue.enqueue(sealed(&format!("p{i}"))));
        }
        await_attempts(&spy, 1).await;
        queue.cancel();
        // The running turn is abandoned and the queued ones are never
        // picked up.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(spy.attempted.load(Ordering::SeqCst), 1);
        assert_eq!(spy.completed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn dropping_the_queue_drains_the_backlog_without_cancelling() {
        let dir = tempfile::tempdir().unwrap();
        let spy = Arc::new(TurnSpy::default());
        let queue = CorrectionQueue::spawn_with(
            None,
            test_storage(dir.path()),
            1,
            1,
            spy.turn(Duration::from_millis(20)),
            Duration::from_secs(5),
        );
        for i in 0..3 {
            assert!(queue.enqueue(sealed(&format!("p{i}"))));
        }
        // Stop drops the queue without an explicit cancellation (design
        // decision 4): the watch sender goes away with it, which must read
        // as teardown — the backlog keeps draining until it is empty.
        drop(queue);
        await_completions(&spy, 3).await;
        assert_eq!(spy.attempted.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn a_correction_lands_only_while_the_row_still_matches() {
        let dir = tempfile::tempdir().unwrap();
        let storage = test_storage(dir.path());
        let meeting = storage
            .create_active_meeting("meeting", "queue commit test", 0)
            .unwrap();
        // Segments reference people(id), so the test speaker must exist.
        let speaker = storage.ensure_speaker("Queue Test").unwrap();
        let row = storage
            .append_meeting_segment(
                meeting,
                &SegmentInput {
                    speaker_id: Some(speaker),
                    start_ms: 100,
                    end_ms: 200,
                    text: "raw text".to_string(),
                    chapter_title: None,
                    is_overlapping: false,
                },
            )
            .unwrap();

        // A turn that always answers with the same corrected text.
        let turn: TurnFn = Arc::new(|_lines| {
            Box::pin(async {
                CorrectionOutcome::Corrected("better text".to_string())
            })
        });
        let queue = CorrectionQueue::spawn_with(
            None,
            Arc::clone(&storage),
            meeting,
            1,
            turn,
            Duration::from_secs(5),
        );

        // Sealed snapshot matches the stored row, so the commit lands.
        assert!(queue.enqueue(SealedParagraph {
            row_id: row,
            speaker_id: Some(speaker),
            start_ms: 100,
            end_ms: 200,
            text: "raw text".to_string(),
        }));
        // Poll with the conditional UPDATE itself: it only succeeds once
        // the worker has replaced the text.
        let mut landed = false;
        for _ in 0..80 {
            if storage
                .apply_meeting_segment_correction(
                    meeting, row, 100, 200, Some(speaker), "better text", "probe",
                )
                .unwrap()
            {
                landed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(landed, "correction never reached the stored row");

        // A late snapshot carrying the pre-correction text no longer
        // matches the row, so the stale answer is discarded.
        assert!(queue.enqueue(SealedParagraph {
            row_id: row,
            speaker_id: Some(speaker),
            start_ms: 100,
            end_ms: 200,
            text: "raw text".to_string(),
        }));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            storage
                .apply_meeting_segment_correction(
                    meeting, row, 100, 200, Some(speaker), "probe", "probe2",
                )
                .unwrap(),
            "late result must not overwrite the newer stored text"
        );
        queue.cancel();
    }
}
