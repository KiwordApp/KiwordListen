// Windows meeting monitor (tasks 2.2/2.4).
//
// A 3 s polling task that walks the visible top-level windows, routes the
// candidates through the provider registry, corroborates ambiguous titles
// with the audio-session probe, and feeds the per-(provider, pid) debounce
// state machine. Debounce transitions drive the overlay prompt seam and
// the two tauri-specta events the frontend listens to:
//
//   Started → announce `MeetingDetectedEvent`; show the start prompt when
//             the session is Idle and the anchor is not dismissed.
//   Ended   → announce `MeetingEndedEvent`; hide a stale start prompt, or
//             offer the end hint when a session is recording this process
//             (exactly once per hint cycle).
//
// All mutating state lives in one global `MonitorState`; the tick computes
// state transitions under the lock and applies overlay/event side effects
// after unlocking.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

use super::audio_probe::{self, AudioProbe};
use super::{DebounceState, DebounceTransition, DetectedMeeting, Outcome, ProviderRegistry, SessionAnchor};
use crate::adapters::win_audio_probe::WinAudioProbe;
use crate::listen::processes::{enumerate_windows, resolve_executable_names};
use crate::listen::session::{SessionManager, SessionState};
use crate::listen::status_overlay;

/// Poll cadence; the debounce needs two consecutive polls, so reactions
/// land within ~6 s (task 6.2 tolerance).
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// A confirmed meeting was detected (every pipeline layer passed). The
/// overlay prompt card and the Meetings picker listen for this.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct MeetingDetectedEvent {
    pub provider_id: String,
    pub process_id: u32,
    pub meeting_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_identity: Option<String>,
}

/// The debounced meeting on `process_id` ended (its windows left the
/// meeting shape for two consecutive polls, or the process exited).
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct MeetingEndedEvent {
    pub provider_id: String,
    pub process_id: u32,
    pub meeting_title: String,
}

/// What the monitor should do after a Started debounce transition.
#[derive(Debug, PartialEq, Eq)]
enum StartAction {
    /// Show the start prompt for this meeting.
    Prompt(DetectedMeeting),
    /// Nothing to show (suppressed, or a session is live).
    None,
}

/// What the monitor should do after an Ended debounce transition (task 2.4).
#[derive(Debug, PartialEq, Eq)]
enum EndAction {
    /// A visible start prompt for the ended meeting must go.
    HidePrompt,
    /// Offer the end hint for this anchor (session is recording it).
    Hint(SessionAnchor),
    /// Nothing.
    None,
}

/// What the monitor should do after a user dismissal (task 2.6).
#[derive(Debug, PartialEq, Eq)]
enum DismissAction {
    HidePrompt,
    HideHint,
    None,
}

/// Backend prompt state machine (FR5). Pure logic: the monitor applies the
/// returned actions through the overlay seam and the event bus.
///
/// Note: `end_hint_dismissed` keys on the anchor (not a bare bool) so the
/// dismissal mutes exactly the meeting the user pressed Continue on; a new
/// subject or process starts a fresh hint cycle (task 6.2e: "Continue
/// keeps recording without further hints" — for THIS meeting).
#[derive(Debug, Default)]
struct PromptState {
    /// Start prompt currently visible (session is Idle).
    active: Option<DetectedMeeting>,
    /// Anchor of the end hint currently visible.
    end_hint_shown: Option<SessionAnchor>,
    /// Anchor the user dismissed (start prompt); never re-raised while
    /// current; lifted when the meeting ends or the anchor changes.
    suppressed: Option<SessionAnchor>,
    /// Anchor whose end hint the user dismissed (Continue).
    end_hint_dismissed: Option<SessionAnchor>,
}

impl PromptState {
    /// A meeting just crossed the Started threshold.
    fn on_started(&mut self, meeting: DetectedMeeting, session_idle: bool) -> StartAction {
        let anchor = SessionAnchor::of(&meeting);
        // A different anchor ends the previous hint cycle (subject/PID
        // change ⇒ fresh hints); the same anchor stays muted (6.2e).
        if self.end_hint_dismissed.as_ref() != Some(&anchor) {
            self.end_hint_dismissed = None;
        }
        // Observing a different anchor lifts the dismissal (FR5).
        if self.suppressed.as_ref() != Some(&anchor) {
            self.suppressed = None;
        }
        // Session wins (task 6.2d): never interrupt a live session, and a
        // dismissed anchor stays quiet while it remains current.
        if !session_idle || self.suppressed.as_ref() == Some(&anchor) {
            return StartAction::None;
        }
        self.active = Some(meeting.clone());
        StartAction::Prompt(meeting)
    }

    /// A meeting just crossed the Ended threshold (task 2.4 routing).
    fn on_ended(&mut self, anchor: &SessionAnchor, session_pid: Option<u32>) -> EndAction {
        // Housekeeping per task 2.4: a dismissal of the ended anchor is
        // stale (the next meeting cycle prompts again).
        if self.suppressed.as_ref() == Some(anchor) {
            self.suppressed = None;
        }
        // A visible start prompt for this meeting just became stale.
        if self
            .active
            .as_ref()
            .is_some_and(|meeting| SessionAnchor::of(meeting) == *anchor)
        {
            self.active = None;
            return EndAction::HidePrompt;
        }
        // Recording this very meeting? Offer stop-and-finalize once per
        // hint cycle; a dismissed hint mutes exactly this anchor.
        if session_pid == Some(anchor.process_id)
            && self.end_hint_dismissed.as_ref() != Some(anchor)
        {
            self.end_hint_shown = Some(anchor.clone());
            return EndAction::Hint(anchor.clone());
        }
        EndAction::None
    }

    /// The user pressed Dismiss on the visible card (task 2.6). Only the
    /// currently shown anchor is affected.
    fn on_dismiss(&mut self, provider_id: &str, process_id: u32) -> DismissAction {
        if let Some(meeting) = &self.active {
            if meeting.provider_id == provider_id && meeting.process_id == process_id {
                let meeting = self.active.take().expect("checked above");
                self.suppressed = Some(SessionAnchor::of(&meeting));
                return DismissAction::HidePrompt;
            }
        }
        if let Some(anchor) = &self.end_hint_shown {
            if anchor.provider_id == provider_id && anchor.process_id == process_id {
                let anchor = self.end_hint_shown.take().expect("checked above");
                self.end_hint_dismissed = Some(anchor);
                return DismissAction::HideHint;
            }
        }
        DismissAction::None
    }
}

/// One per-(provider, pid) debounce slot plus the last confirmed subject,
/// which the Ended transition needs to build the anchor/event payload.
#[derive(Default)]
struct DebounceEntry {
    state: DebounceState,
    last_title: Option<String>,
}

/// All monitor state shared between the polling task and the dismiss
/// command (exactly one monitor per process ⇒ a global is the honest
/// shape; tauri-managed state cannot hold the tokio task's interior).
#[derive(Default)]
struct MonitorState {
    debounce: HashMap<(&'static str, u32), DebounceEntry>,
    prompt: PromptState,
}

static MONITOR: OnceLock<Mutex<MonitorState>> = OnceLock::new();

fn monitor_state() -> &'static Mutex<MonitorState> {
    MONITOR.get_or_init(|| Mutex::new(MonitorState::default()))
}

// Read-only pipeline pieces; safe to share without a mutex.
static REGISTRY: OnceLock<ProviderRegistry> = OnceLock::new();
static PROBE: OnceLock<Box<dyn AudioProbe>> = OnceLock::new();

/// Whether automatic detection is enabled (FR12). Read from the regular
/// settings store on every tick so the toggle applies without a restart.
fn auto_detect_enabled(app: &AppHandle) -> bool {
    crate::settings::get_settings(app).auto_detect_meetings
}

/// Spawn the monitor loop from app setup (task 2.5). Idempotent.
pub fn spawn(app: AppHandle) {
    monitor_state();
    REGISTRY.get_or_init(ProviderRegistry::new);
    PROBE.get_or_init(|| Box::new(WinAudioProbe));
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(POLL_INTERVAL);
        loop {
            interval.tick().await;
            if let Err(e) = tick(&app) {
                log::warn!("meeting monitor tick failed: {e:#}");
            }
        }
    });
}

/// Handle a user dismissal from the overlay prompt card (task 2.6);
/// called by the `dismiss_meeting_prompt` command.
pub fn dismiss(app: &AppHandle, provider_id: &str, process_id: u32) {
    let action = {
        let mut state = monitor_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.prompt.on_dismiss(provider_id, process_id)
    };
    match action {
        DismissAction::HidePrompt | DismissAction::HideHint => {
            status_overlay::hide_meeting_prompt(app)
        }
        DismissAction::None => {}
    }
}

/// Side effects to apply after the state lock is released.
enum Action {
    EmitDetected(DetectedMeeting),
    ShowPrompt(DetectedMeeting),
    EmitEnded {
        provider_id: &'static str,
        process_id: u32,
        title: String,
    },
    ShowEndHint(SessionAnchor),
    HidePrompt,
}

/// One poll: enumerate → classify → gate → debounce → act.
fn tick(app: &AppHandle) -> anyhow::Result<()> {
    if !auto_detect_enabled(app) {
        return Ok(());
    }
    let registry = REGISTRY.get_or_init(ProviderRegistry::new);
    let probe = PROBE
        .get_or_init(|| Box::new(WinAudioProbe) as Box<dyn AudioProbe>);

    let candidates = enumerate_windows()?;
    let own_pid = std::process::id();
    let candidates = resolve_executable_names(candidates, own_pid);

    let (session_idle, session_pid) = {
        let manager = app.state::<SessionManager>();
        (
            manager.state() == SessionState::Idle,
            manager.process_id(),
        )
    };

    // Pipeline layers 1–3 for every candidate window a provider claims.
    // One positive window is enough per (provider, pid); only Ambiguous
    // titles pay for the audio probe (KnownView was rejected by layer 2).
    let mut confirmed: HashMap<(&'static str, u32), DetectedMeeting> = HashMap::new();
    for window in &candidates {
        let Some(executable) = window.executable_name.as_deref() else {
            continue;
        };
        let Some(inspection) =
            registry.inspect_all(executable, &window.window_title, window.process_id)
        else {
            continue;
        };
        let key = (inspection.provider_id, inspection.process_id);
        if confirmed.contains_key(&key) {
            continue;
        }
        let audio_active = match &inspection.outcome {
            Outcome::Ambiguous { .. } => probe.is_active(inspection.process_id),
            _ => false,
        };
        if let Some(meeting) = audio_probe::decide(
            inspection.provider_id,
            inspection.process_id,
            inspection.outcome,
            audio_active,
        ) {
            confirmed.insert(key, meeting);
        }
    }

    // Debounce + prompt state machine (pure); side effects after unlock.
    let mut actions: Vec<Action> = Vec::new();
    {
        let mut state = monitor_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        // Positive polls.
        for (key, meeting) in &confirmed {
            let entry = state.debounce.entry(*key).or_default();
            let transition = entry.state.feed(true);
            entry.last_title = Some(meeting.meeting_title.clone());
            if transition == DebounceTransition::Started {
                // Every started meeting is announced; whether to prompt is
                // the state machine's decision (Idle-only + suppression).
                actions.push(Action::EmitDetected(meeting.clone()));
                if let StartAction::Prompt(prompt) =
                    state.prompt.on_started(meeting.clone(), session_idle)
                {
                    actions.push(Action::ShowPrompt(prompt));
                }
            }
        }

        // Tracked keys that did not confirm this poll feed negative polls;
        // the Ended transition removes the entry so a later re-join starts
        // from a clean streak.
        let stale: Vec<(&'static str, u32)> = state
            .debounce
            .keys()
            .filter(|key| !confirmed.contains_key(*key))
            .copied()
            .collect();
        for key in stale {
            let Some(entry) = state.debounce.get_mut(&key) else {
                continue;
            };
            let transition = entry.state.feed(false);
            if transition != DebounceTransition::Ended {
                continue;
            }
            let title = entry.last_title.clone().unwrap_or_default();
            state.debounce.remove(&key);
            let anchor = SessionAnchor {
                provider_id: key.0,
                process_id: key.1,
                meeting_title: title.clone(),
            };
            actions.push(Action::EmitEnded {
                provider_id: key.0,
                process_id: key.1,
                title,
            });
            match state.prompt.on_ended(&anchor, session_pid) {
                EndAction::HidePrompt => actions.push(Action::HidePrompt),
                EndAction::Hint(hint) => actions.push(Action::ShowEndHint(hint)),
                EndAction::None => {}
            }
        }

        // Session wins: a session that started while a prompt was visible
        // retires it (task 3.1 clears the form on session transitions; the
        // monitor keeps its own bookkeeping honest on the next tick).
        if !session_idle && state.prompt.active.take().is_some() {
            actions.push(Action::HidePrompt);
        }
    }

    for action in actions {
        match action {
            Action::EmitDetected(meeting) => {
                let _ = MeetingDetectedEvent {
                    provider_id: meeting.provider_id.to_string(),
                    process_id: meeting.process_id,
                    meeting_title: meeting.meeting_title.clone(),
                    user_identity: meeting.user_identity.clone(),
                }
                .emit(app);
            }
            Action::ShowPrompt(meeting) => status_overlay::show_meeting_prompt(app, &meeting),
            Action::EmitEnded {
                provider_id,
                process_id,
                title,
            } => {
                let _ = MeetingEndedEvent {
                    provider_id: provider_id.to_string(),
                    process_id,
                    meeting_title: title,
                }
                .emit(app);
            }
            Action::ShowEndHint(anchor) => status_overlay::show_meeting_end_hint(app, &anchor),
            Action::HidePrompt => status_overlay::hide_meeting_prompt(app),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        DismissAction, EndAction, PromptState, SessionAnchor, StartAction, DetectedMeeting,
    };

    fn meeting(title: &str, pid: u32) -> DetectedMeeting {
        DetectedMeeting {
            provider_id: "teams",
            process_id: pid,
            meeting_title: title.to_string(),
            user_identity: None,
        }
    }

    fn anchor(title: &str, pid: u32) -> SessionAnchor {
        SessionAnchor::of(&meeting(title, pid))
    }

    #[test]
    fn started_prompts_when_idle_and_session_wins_when_live() {
        let mut prompt = PromptState::default();
        assert_eq!(
            prompt.on_started(meeting("standup", 7), true),
            StartAction::Prompt(meeting("standup", 7))
        );
        // A live session never gets a start prompt (6.2d).
        assert_eq!(prompt.on_started(meeting("1:1", 8), false), StartAction::None);
    }

    #[test]
    fn dismissed_anchor_survives_until_ended() {
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true),
            StartAction::Prompt(_)
        ));
        assert_eq!(
            prompt.on_dismiss("teams", 7),
            DismissAction::HidePrompt
        );
        // Debounce re-fired Started (single negative dipped the streak) with
        // no Ended in between: the dismissal holds.
        assert_eq!(prompt.on_started(meeting("standup", 7), true), StartAction::None);
        // The meeting ends: the dismissal is cleared (task 2.4)...
        assert_eq!(prompt.on_ended(&anchor("standup", 7), None), EndAction::None);
        // ...so the same anchor re-raising afterwards prompts again.
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true),
            StartAction::Prompt(_)
        ));
    }

    #[test]
    fn dismissal_tracks_the_anchor_not_the_process() {
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true),
            StartAction::Prompt(_)
        ));
        assert_eq!(prompt.on_dismiss("teams", 7), DismissAction::HidePrompt);
        // Subject change on the same process lifts the suppression (FR5).
        assert!(matches!(
            prompt.on_started(meeting("1:1", 7), true),
            StartAction::Prompt(_)
        ));
    }

    #[test]
    fn end_hint_routes_to_recorded_meeting_and_dismisses_once() {
        let mut prompt = PromptState::default();
        let ended = anchor("standup", 7);
        // Not recording, or recording another process: silent.
        assert_eq!(prompt.on_ended(&ended, None), EndAction::None);
        assert_eq!(prompt.on_ended(&ended, Some(99)), EndAction::None);
        // Recording THIS process: hint.
        assert_eq!(
            prompt.on_ended(&ended, Some(7)),
            EndAction::Hint(ended.clone())
        );
        // Continue mutes exactly this anchor (6.2e).
        assert_eq!(prompt.on_dismiss("teams", 7), DismissAction::HideHint);
        assert_eq!(prompt.on_ended(&ended, Some(7)), EndAction::None);
        // A new subject (same process) starts a fresh hint cycle.
        let next = anchor("1:1", 7);
        assert_eq!(prompt.on_started(meeting("1:1", 7), false), StartAction::None);
        assert_eq!(
            prompt.on_ended(&next, Some(7)),
            EndAction::Hint(next)
        );
    }

    #[test]
    fn dismissal_targets_only_the_visible_card() {
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true),
            StartAction::Prompt(_)
        ));
        // Wrong pid/provider: nothing dismisses, prompt stays.
        assert_eq!(prompt.on_dismiss("teams", 99), DismissAction::None);
        assert_eq!(prompt.on_dismiss("zoom", 7), DismissAction::None);
        assert!(prompt.active.is_some());
    }
}
