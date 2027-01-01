// Meeting detection provider framework (cross-platform, pure).
//
// This module owns the provider abstraction, the per-window inspection
// routing, the debounce state machine, and the SessionAnchor identity used
// for prompt suppression. Everything here is OS-free and unit-tested on
// every platform; the Windows polling monitor and audio-session probe live
// in `win_monitor.rs` / `win_audio_probe.rs` and only wire these pieces
// together.
//
// Detection pipeline (layered so each layer can only reduce false
// positives):
//   1. provider hard anchors (`inspect`, locale-independent)
//   2. localized static-view rejection (provider data tables)
//   3. audio corroboration gate (`audio_probe::decide`, probe injected)
//   4. debounce + suppression (here; the monitor feeds poll results in)

use async_trait::async_trait;

pub mod audio_probe;
pub mod providers;

#[cfg(windows)]
pub mod win_monitor;

/// One confirmed meeting candidate produced by the full pipeline (all
/// layers passed, including the audio gate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedMeeting {
    /// Stable provider id, e.g. `"teams"`; used in events and anchor keys.
    pub provider_id: &'static str,
    /// Process owning the meeting window (loopback capture target).
    pub process_id: u32,
    /// Meeting subject extracted from the window title, e.g. `"test"`.
    pub meeting_title: String,
    /// Signed-in account segment, e.g. `"kevin.cheng@robzo.ai"`.
    pub user_identity: Option<String>,
}

/// Outcome of one provider inspection of a candidate window (pipeline
/// layers 1–2). The audio gate (layer 3) turns `Ambiguous` into a
/// [`DetectedMeeting`] when a probe corroborates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Hard anchors failed: not this provider's window shape at all.
    NotMeeting,
    /// Anchors matched but the context is a known static view (localized
    /// table hit) — never a meeting; no audio probe needed.
    KnownView,
    /// Anchors matched and the context is unknown: could be a meeting
    /// subject or an uncovered localized view name; title alone cannot
    /// tell, so the audio gate must decide.
    Ambiguous {
        meeting_title: String,
        user_identity: Option<String>,
    },
}

/// Per-app extension point (FR8): classifies windows of one conferencing
/// app. Implementations must be pure — no OS access — so they are trivially
/// unit-testable with raw strings.
///
/// Adding a provider (Zoom, Meet, …) means one new file plus one entry in
/// [`providers::builtin_providers`]; monitor, overlay, picker and events
/// need no changes.
#[async_trait]
pub trait MeetingProvider: Send + Sync {
    /// Stable id, used in events and suppression keys.
    fn id(&self) -> &'static str;

    /// Lowercase executable names this provider claims (e.g.
    /// `["ms-teams.exe"]`). Matched case-insensitively.
    fn executable_names(&self) -> &[&str];

    /// Providers without a speaker adapter can still capture meeting audio.
    #[cfg(windows)]
    fn speaker_observer(&self) -> Option<Box<dyn super::MeetingObserver>> {
        None
    }

    /// Pure three-layer classifier (pipeline layers 1–2). Returns the
    /// [`Outcome`] for one candidate window; must not touch the OS.
    ///
    /// Note: unlike a plain `Option<DetectedMeeting>` classifier, the
    /// ambiguous case stays unresolved here because the audio corroboration
    /// gate (layer 3) is applied by the monitor with an injected probe.
    fn inspect(&self, executable: &str, window_title: &str) -> Outcome;

    /// Case-insensitive executable-name match against
    /// [`MeetingProvider::executable_names`].
    fn claims_executable(&self, executable: &str) -> bool {
        self.executable_names()
            .iter()
            .any(|name| name.eq_ignore_ascii_case(executable))
    }

    /// Optional async identity probe (future UIA use). Default: `None`.
    async fn query_user_identity(&self, _process_id: u32) -> Option<String> {
        None
    }

    /// Optional async metadata enrichment hook (future calendar/contacts
    /// integration): may fill `meeting` in place. Default no-op keeps v1
    /// free of any calendar dependency.
    async fn enrich_metadata(&self, _meeting: &mut DetectedMeeting) {}
}

/// Result of routing one candidate window through every provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    pub provider_id: &'static str,
    pub process_id: u32,
    pub outcome: Outcome,
}

/// Aggregate of all builtin providers; routes candidate windows to the
/// provider claiming the executable.
pub struct ProviderRegistry {
    providers: Vec<Box<dyn MeetingProvider>>,
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProviderRegistry {
    /// Registry over the builtin provider set.
    pub fn new() -> Self {
        Self {
            providers: providers::builtin_providers(),
        }
    }

    /// Registry over an explicit provider set (tests, future config).
    pub fn with_providers(providers: Vec<Box<dyn MeetingProvider>>) -> Self {
        Self { providers }
    }

    /// Run every provider against one candidate window; the first provider
    /// claiming the executable wins (providers are disjoint by executable).
    /// `None` when no provider claims this executable.
    pub fn inspect_all(
        &self,
        executable: &str,
        window_title: &str,
        process_id: u32,
    ) -> Option<Inspection> {
        let provider = self
            .providers
            .iter()
            .find(|provider| provider.claims_executable(executable))?;
        Some(Inspection {
            provider_id: provider.id(),
            process_id,
            outcome: provider.inspect(executable, window_title),
        })
    }

    /// True when any provider claims `executable` (picker filter, FR8).
    pub fn matches_any_executable(&self, executable: &str) -> bool {
        self.providers
            .iter()
            .any(|provider| provider.claims_executable(executable))
    }
}

/// True when any builtin provider claims `executable` (picker filter, FR8).
/// Convenience free function for call sites that do not hold a registry.
pub fn matches_any_executable(executable: &str) -> bool {
    providers::builtin_providers()
        .iter()
        .any(|provider| provider.claims_executable(executable))
}

/// Confirmed subject for `process_id` at Meeting start, when known: the
/// Windows monitor's live/one-shot lookup, or `None` when no subject is
/// available (or off Windows, which has no monitor).
#[cfg(windows)]
pub fn current_title(process_id: u32) -> Option<String> {
    win_monitor::current_title(process_id)
}

/// Non-Windows builds have no meeting monitor, so no captured subject.
#[cfg(not(windows))]
pub fn current_title(_process_id: u32) -> Option<String> {
    None
}

/// Number of consecutive positive polls before a meeting counts as started.
pub const DEBOUNCE_IN: u32 = 2;
/// Number of consecutive negative polls before a meeting counts as ended.
pub const DEBOUNCE_OUT: u32 = 2;

/// Transition reported by [`DebounceState::feed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebounceTransition {
    /// Two consecutive positive polls: the meeting counts as started.
    Started,
    /// Two consecutive negative polls: the meeting counts as ended.
    Ended,
    /// No threshold crossed on this poll.
    None,
}

/// Per-(provider, process) debounce state machine (FR3): a meeting starts
/// after [`DEBOUNCE_IN`] consecutive positive polls and ends after
/// [`DEBOUNCE_OUT`] consecutive negative polls (~6 s at the 3 s tick), so
/// transient blips (notification sounds, brief focus changes) cannot
/// cross a threshold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DebounceState {
    positive_streak: u32,
    negative_streak: u32,
}

impl DebounceState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one poll result; each threshold transition fires exactly once
    /// (when the streak counter hits the constant, further same-polarity
    /// polls keep counting but never re-fire).
    pub fn feed(&mut self, detected: bool) -> DebounceTransition {
        if detected {
            self.positive_streak += 1;
            self.negative_streak = 0;
            if self.positive_streak == DEBOUNCE_IN {
                DebounceTransition::Started
            } else {
                DebounceTransition::None
            }
        } else {
            self.negative_streak += 1;
            self.positive_streak = 0;
            if self.negative_streak == DEBOUNCE_OUT {
                DebounceTransition::Ended
            } else {
                DebounceTransition::None
            }
        }
    }
}

/// Meeting identity (FR5): the unit of prompts and suppression. Deliberately
/// keying on `(provider, pid, subject)` instead of HWND — Teams recreates
/// top-level windows (e.g. popping the meeting out), which would orphan an
/// HWND-keyed suppression; PID + subject survives that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAnchor {
    pub provider_id: &'static str,
    pub process_id: u32,
    pub meeting_title: String,
}

impl SessionAnchor {
    /// Anchor of a confirmed detection.
    pub fn of(meeting: &DetectedMeeting) -> Self {
        Self {
            provider_id: meeting.provider_id,
            process_id: meeting.process_id,
            meeting_title: meeting.meeting_title.clone(),
        }
    }
}

/// Suppression bookkeeping for the current anchor (FR5): a dismissed anchor
/// is never re-raised while it stays current; the meeting ending or the
/// subject changing lifts the suppression (a new anchor = fresh prompt).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SuppressionState {
    suppressed: Option<SessionAnchor>,
}

impl SuppressionState {
    /// Record a user dismissal of `anchor`.
    pub fn dismiss(&mut self, anchor: SessionAnchor) {
        self.suppressed = Some(anchor);
    }

    /// True while `anchor` is the dismissed one.
    pub fn is_suppressed(&self, anchor: &SessionAnchor) -> bool {
        self.suppressed.as_ref() == Some(anchor)
    }

    /// Feed every confirmed detection through here: observing an anchor
    /// different from the suppressed one lifts the suppression (meeting
    /// ended or subject changed); the same anchor stays suppressed.
    pub fn observe(&mut self, anchor: &SessionAnchor) {
        if !self.is_suppressed(anchor) {
            self.suppressed = None;
        }
    }

    /// Drop any suppression (meeting ended for the anchor).
    pub fn clear(&mut self) {
        self.suppressed = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DebounceState, DebounceTransition, DetectedMeeting, ProviderRegistry, SessionAnchor,
        SuppressionState, DEBOUNCE_IN, DEBOUNCE_OUT,
    };
    use crate::adapters::meeting_detection::Outcome;

    fn meeting(title: &str, pid: u32) -> DetectedMeeting {
        DetectedMeeting {
            provider_id: "teams",
            process_id: pid,
            meeting_title: title.to_string(),
            user_identity: Some("user@example.com".to_string()),
        }
    }

    #[test]
    fn debounce_fires_started_after_two_consecutive_positives() {
        let mut state = DebounceState::new();
        assert_eq!(state.feed(true), DebounceTransition::None);
        assert_eq!(state.feed(true), DebounceTransition::Started);
        // Further positives never re-fire.
        assert_eq!(state.feed(true), DebounceTransition::None);
    }

    #[test]
    fn debounce_single_positive_does_not_fire() {
        assert_eq!(DEBOUNCE_IN, 2);
        let mut state = DebounceState::new();
        assert_eq!(state.feed(true), DebounceTransition::None);
        // A negative resets the positive streak.
        assert_eq!(state.feed(false), DebounceTransition::None);
        assert_eq!(state.feed(true), DebounceTransition::None);
        assert_eq!(state.feed(true), DebounceTransition::Started);
    }

    #[test]
    fn debounce_fires_ended_after_two_consecutive_negatives() {
        let mut state = DebounceState::new();
        state.feed(true);
        state.feed(true);
        assert_eq!(state.feed(false), DebounceTransition::None);
        assert_eq!(state.feed(false), DebounceTransition::Ended);
        // Further negatives never re-fire.
        assert_eq!(state.feed(false), DebounceTransition::None);
        // And a fresh meeting can start again.
        assert_eq!(state.feed(true), DebounceTransition::None);
        assert_eq!(state.feed(true), DebounceTransition::Started);
    }

    #[test]
    fn debounce_negative_streak_is_reset_by_positives() {
        assert_eq!(DEBOUNCE_OUT, 2);
        let mut state = DebounceState::new();
        state.feed(true);
        state.feed(true);
        state.feed(false);
        state.feed(true);
        assert_eq!(state.feed(false), DebounceTransition::None);
        assert_eq!(state.feed(false), DebounceTransition::Ended);
    }

    fn anchor(title: &str, pid: u32) -> SessionAnchor {
        SessionAnchor::of(&meeting(title, pid))
    }

    #[test]
    fn dismissed_anchor_stays_suppressed_while_current() {
        let mut suppression = SuppressionState::default();
        let a = anchor("standup", 7);
        suppression.dismiss(a.clone());
        // The poller keeps seeing the same meeting every tick.
        for _ in 0..10 {
            suppression.observe(&a);
            assert!(suppression.is_suppressed(&a));
        }
    }

    #[test]
    fn subject_change_lifts_suppression() {
        let mut suppression = SuppressionState::default();
        let a = anchor("standup", 7);
        suppression.dismiss(a);
        let b = anchor("design review", 7);
        suppression.observe(&b);
        assert!(!suppression.is_suppressed(&b));
    }

    #[test]
    fn different_process_lifts_suppression() {
        let mut suppression = SuppressionState::default();
        suppression.dismiss(anchor("standup", 7));
        let next = anchor("standup", 99);
        suppression.observe(&next);
        assert!(!suppression.is_suppressed(&next));
    }

    #[test]
    fn clear_lifts_suppression() {
        let mut suppression = SuppressionState::default();
        let a = anchor("standup", 7);
        suppression.dismiss(a.clone());
        suppression.clear();
        assert!(!suppression.is_suppressed(&a));
    }

    #[test]
    fn registry_routes_team_windows_and_rejects_others() {
        let registry = ProviderRegistry::new();
        let inspection = registry.inspect_all(
            "ms-teams.exe",
            "ms-teams.exe - test | Org | user@example.com | Microsoft Teams",
            42,
        );
        let inspection = inspection.expect("teams executable must be claimed");
        assert_eq!(inspection.provider_id, "teams");
        assert_eq!(inspection.process_id, 42);
        assert_eq!(
            inspection.outcome,
            Outcome::Ambiguous {
                meeting_title: "test".to_string(),
                user_identity: Some("user@example.com".to_string()),
            }
        );
        // The Zoom client is claimed by its own provider now: a title
        // without the brand label routes there with a `NotMeeting`
        // outcome instead of staying unclaimed.
        let inspection = registry
            .inspect_all("zoom.exe", "anything | x | y | Microsoft Teams", 42)
            .expect("zoom executable must be claimed");
        assert_eq!(inspection.provider_id, "zoom");
        assert_eq!(inspection.outcome, Outcome::NotMeeting);
        // Executables no provider claims stay unclaimed.
        assert!(registry
            .inspect_all("notepad.exe", "anything | x | y | Microsoft Teams", 42)
            .is_none());
        assert!(registry.matches_any_executable("Teams.exe"));
        assert!(registry.matches_any_executable("zoom.exe"));
        assert!(!registry.matches_any_executable("notepad.exe"));
    }

    #[test]
    fn registry_passes_through_provider_outcome() {
        let registry = ProviderRegistry::new();
        // Calendar in English is a known static view (layer 2 rejection).
        let inspection = registry
            .inspect_all(
                "ms-teams.exe",
                "ms-teams.exe - Calendar | Org | user@example.com | Microsoft Teams",
                42,
            )
            .unwrap();
        assert_eq!(inspection.outcome, Outcome::KnownView);
    }
}
