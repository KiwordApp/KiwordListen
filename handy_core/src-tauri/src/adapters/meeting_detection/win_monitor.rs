// Windows meeting monitor (tasks 2.2/2.4).
//
// A 3 s polling task that walks the visible top-level windows, routes the
// candidates through the provider registry, corroborates ambiguous titles
// with the audio-session probe, and feeds the per-(provider, pid) debounce
// state machine. Debounce transitions drive the overlay prompt seam and
// the two tauri-specta events the frontend listens to:
//
//   Started → announce `MeetingDetectedEvent`; show the start prompt when
//             the session is Idle and the meeting instance was not declined.
//   Ended   → announce `MeetingEndedEvent`; hide a stale start prompt, or
//             auto-stop a session that is recording the ended process.
//
// All mutating state lives in one global `MonitorState`; the tick computes
// state transitions under the lock and applies overlay/event side effects
// after unlocking.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

use super::audio_probe::{self, AudioProbe};
use super::{DebounceState, DebounceTransition, DetectedMeeting, Outcome, ProviderRegistry, SessionAnchor};
use crate::adapters::win_audio_probe::WinAudioProbe;
use crate::listen::processes::{enumerate_windows, resolve_executable_names, RawWindow};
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
    /// A session is recording the ended process: stop and finalize it.
    AutoStop,
    /// Nothing.
    None,
}

/// What the monitor should do after a user dismissal (task 2.6).
#[derive(Debug, PartialEq, Eq)]
enum DismissAction {
    HidePrompt,
    None,
}

/// Identity of one meeting instance: the process plus the instant its
/// detection crossed the Started threshold. A declined meeting is muted by
/// this pair, so mid-meeting title changes and quick re-joins (same
/// instance) can never re-arm the prompt, while a genuinely new meeting
/// (fresh start time) prompts again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EndedMeeting {
    process_id: u32,
    ended_at: Instant,
    started_at: Instant,
}

/// A detection loss shorter than this is the same meeting coming back
/// (window minimized past the debounce, lock screen, …); anything later is
/// a new meeting on the same process.
const REJOIN_COOLDOWN: Duration = Duration::from_secs(90);

/// Start time of a detection reappearing within the cooldown: continues
/// the ended instance; anything else starts fresh at `now`.
fn continue_or_start(last_ended: Option<&EndedMeeting>, process_id: u32, now: Instant) -> Instant {
    match last_ended {
        Some(ended)
            if ended.process_id == process_id
                && now.duration_since(ended.ended_at) < REJOIN_COOLDOWN =>
        {
            ended.started_at
        }
        _ => now,
    }
}

/// Backend prompt state machine (FR5). Pure logic: the monitor applies the
/// returned actions through the overlay seam and the event bus.
#[derive(Debug, Default)]
struct PromptState {
    /// Start prompt currently visible (session is Idle), with the start
    /// time that identifies its meeting instance.
    active: Option<(DetectedMeeting, Instant)>,
    /// The meeting instance the user declined: never re-prompted, even
    /// across title changes or a re-join within the cooldown.
    suppressed: Option<(u32, Instant)>,
    /// Most recent ended meeting, for rejoin-cooldown bookkeeping.
    last_ended: Option<EndedMeeting>,
}

impl PromptState {
    /// A meeting just crossed the Started threshold.
    fn on_started(
        &mut self,
        meeting: DetectedMeeting,
        session_idle: bool,
        started_at: Instant,
    ) -> StartAction {
        // Session wins (task 6.2d): never interrupt a live session, and a
        // declined meeting instance stays quiet for its whole life.
        if !session_idle || self.suppressed == Some((meeting.process_id, started_at)) {
            return StartAction::None;
        }
        self.active = Some((meeting.clone(), started_at));
        StartAction::Prompt(meeting)
    }

    /// A meeting just crossed the Ended threshold (task 2.4 routing).
    fn on_ended(
        &mut self,
        anchor: &SessionAnchor,
        session_pid: Option<u32>,
        started_at: Instant,
        now: Instant,
    ) -> EndAction {
        // Bookkeeping: remember the end so a quick re-join continues this
        // meeting instance (and its suppression) instead of re-arming.
        self.last_ended = Some(EndedMeeting {
            process_id: anchor.process_id,
            ended_at: now,
            started_at,
        });
        // A visible start prompt for this meeting just became stale.
        if let Some((meeting, _)) = &self.active {
            if SessionAnchor::of(meeting) == *anchor {
                self.active = None;
                return EndAction::HidePrompt;
            }
        }
        // Recording this very meeting? Stop and finalize automatically.
        if session_pid == Some(anchor.process_id) {
            return EndAction::AutoStop;
        }
        EndAction::None
    }

    /// The user pressed Dismiss on the visible card (task 2.6). Only the
    /// currently shown meeting is affected; it is muted by its instance
    /// identity (process + start time), not its title.
    fn on_dismiss(&mut self, provider_id: &str, process_id: u32) -> DismissAction {
        if let Some((meeting, started_at)) = &self.active {
            if meeting.provider_id == provider_id && meeting.process_id == process_id {
                let (_, started_at) = self.active.take().expect("checked above");
                self.suppressed = Some((process_id, started_at));
                return DismissAction::HidePrompt;
            }
        }
        DismissAction::None
    }
}

/// One per-(provider, pid) debounce slot plus the meeting's start time and
/// last confirmed subject, which the Ended transition needs to build the
/// anchor/event payload.
#[derive(Default)]
struct DebounceEntry {
    state: DebounceState,
    meeting_started_at: Option<Instant>,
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

impl MonitorState {
    /// Trimmed, non-empty subject of a live meeting on `process_id`
    /// (`meeting_started_at` marks a confirmed instance), or `None` when
    /// the monitor holds no such entry.
    fn current_title(&self, process_id: u32) -> Option<String> {
        self.debounce
            .iter()
            .find(|((_, pid), entry)| *pid == process_id && entry.meeting_started_at.is_some())
            .and_then(|(_, entry)| entry.last_title.as_deref())
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
    }

    /// Drop every debounce slot and the visible prompt (auto-detection
    /// turned off). Returns whether a prompt was visible so the caller
    /// hides it.
    fn clear(&mut self) -> bool {
        self.debounce.clear();
        self.prompt.active.take().is_some()
    }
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
        DismissAction::HidePrompt => status_overlay::hide_meeting_prompt(app),
        DismissAction::None => {}
    }
}

/// Confirmed subject for `process_id` at Meeting start: the live monitor
/// entry when auto-detection already confirmed it, otherwise a one-shot
/// window classification that skips the audio gate.
pub fn current_title(process_id: u32) -> Option<String> {
    let from_monitor = {
        let state = monitor_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.current_title(process_id)
    };
    from_monitor.or_else(|| one_shot_title(process_id))
}

/// Drop stale detection state when `auto_detect_meetings` is turned off,
/// so a previous meeting on a long-lived process can never bleed into a
/// later manual start.
pub fn clear(app: &AppHandle) {
    let had_prompt = {
        let mut state = monitor_state()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.clear()
    };
    if had_prompt {
        status_overlay::hide_meeting_prompt(app);
    }
}

/// One-shot classification for `process_id` over the current window set.
fn one_shot_title(process_id: u32) -> Option<String> {
    let registry = REGISTRY.get_or_init(ProviderRegistry::new);
    let own_pid = std::process::id();
    let candidates = enumerate_windows().ok()?;
    let candidates: Vec<RawWindow> = candidates
        .into_iter()
        .filter(|window| window.process_id == process_id)
        .collect();
    let candidates = resolve_executable_names(candidates, own_pid);
    classify_title(registry, &candidates)
}

/// First trimmed, non-empty `Ambiguous` subject among `candidates`
/// (already filtered by PID and with executables resolved). The user
/// explicitly chose this conference process, so the audio gate is skipped.
fn classify_title(registry: &ProviderRegistry, candidates: &[RawWindow]) -> Option<String> {
    for window in candidates {
        let Some(executable) = window.executable_name.as_deref() else {
            continue;
        };
        let Some(inspection) =
            registry.inspect_all(executable, &window.window_title, window.process_id)
        else {
            continue;
        };
        if let Outcome::Ambiguous { meeting_title, .. } = inspection.outcome {
            let trimmed = meeting_title.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Snapshot of the visible start prompt for an overlay webview that
/// (re)attaches late: the native window is already showing the Prompt form,
/// but the one-shot `MeetingDetectedEvent` fired before its listeners
/// registered (app startup racing a live meeting, webview reload), so the
/// card would render as an empty Pill forever. Same pattern as
/// `get_listen_session_state`.
pub fn pending_prompt() -> Option<MeetingDetectedEvent> {
    let state = monitor_state()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state
        .prompt
        .active
        .as_ref()
        .map(|(meeting, _)| MeetingDetectedEvent {
            provider_id: meeting.provider_id.to_string(),
            process_id: meeting.process_id,
            meeting_title: meeting.meeting_title.clone(),
            user_identity: meeting.user_identity.clone(),
        })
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
    AutoStop,
    HidePrompt,
}

/// One poll: enumerate → classify → gate → debounce → act.
fn tick(app: &AppHandle) -> anyhow::Result<()> {
    if !auto_detect_enabled(app) {
        // Turning detection off must not leave stale entries behind for
        // long-lived processes (Teams PIDs span many meetings).
        clear(app);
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
            let last_ended = state.prompt.last_ended;
            let entry = state.debounce.entry(*key).or_default();
            let transition = entry.state.feed(true);
            entry.last_title = Some(meeting.meeting_title.clone());
            if transition == DebounceTransition::Started {
                // Every started meeting is announced; whether to prompt is
                // the state machine's decision (Idle-only + suppression).
                // The start time continues a re-joined instance so a
                // declined meeting stays muted across quick re-joins.
                let started_at =
                    continue_or_start(last_ended.as_ref(), key.1, Instant::now());
                entry.meeting_started_at = Some(started_at);
                actions.push(Action::EmitDetected(meeting.clone()));
                if let StartAction::Prompt(prompt) =
                    state.prompt.on_started(meeting.clone(), session_idle, started_at)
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
            let started_at = entry.meeting_started_at.take().unwrap_or_else(Instant::now);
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
            match state.prompt.on_ended(&anchor, session_pid, started_at, Instant::now()) {
                EndAction::HidePrompt => actions.push(Action::HidePrompt),
                EndAction::AutoStop => actions.push(Action::AutoStop),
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
            Action::AutoStop => {
                // SessionManager::stop is async (finalizing flush) while the
                // tick is sync: run it on the tauri runtime.
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let manager = app.state::<SessionManager>();
                    if let Err(e) = manager.stop(&app).await {
                        log::warn!("auto-stop on meeting end failed: {e:#}");
                    }
                });
            }
            Action::HidePrompt => status_overlay::hide_meeting_prompt(app),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        classify_title, continue_or_start, DismissAction, EndAction, EndedMeeting, MonitorState,
        PromptState, ProviderRegistry, RawWindow, REJOIN_COOLDOWN, SessionAnchor, StartAction,
        DetectedMeeting,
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

    fn ago(secs: u64) -> std::time::Instant {
        std::time::Instant::now() - Duration::from_secs(secs)
    }

    #[test]
    fn started_prompts_when_idle_and_session_wins_when_live() {
        let mut prompt = PromptState::default();
        assert_eq!(
            prompt.on_started(meeting("standup", 7), true, ago(10)),
            StartAction::Prompt(meeting("standup", 7))
        );
        // A live session never gets a start prompt (6.2d).
        assert_eq!(
            prompt.on_started(meeting("1:1", 8), false, ago(5)),
            StartAction::None
        );
    }

    #[test]
    fn declined_instance_is_never_reprompted() {
        let started = ago(100);
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true, started),
            StartAction::Prompt(_)
        ));
        assert_eq!(
            prompt.on_dismiss("teams", 7),
            DismissAction::HidePrompt
        );
        // The same instance (same process, same start time) stays muted no
        // matter how its title changes (FR5, instance identity).
        assert_eq!(
            prompt.on_started(meeting("1:1", 7), true, started),
            StartAction::None
        );
        assert_eq!(
            prompt.on_started(meeting("standup", 7), true, started),
            StartAction::None
        );
    }

    #[test]
    fn rejoin_within_cooldown_continues_the_declined_instance() {
        let started = ago(300);
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true, started),
            StartAction::Prompt(_)
        ));
        assert_eq!(prompt.on_dismiss("teams", 7), DismissAction::HidePrompt);
        // Detection briefly drops (e.g. minimized): the Ended bookkeeping
        // stamps the end so a quick re-join keeps the same start time.
        assert_eq!(
            prompt.on_ended(&anchor("standup", 7), None, started, ago(30)),
            EndAction::None
        );
        let continued = continue_or_start(prompt.last_ended.as_ref(), 7, ago(20));
        assert_eq!(continued, started, "re-join inside the cooldown inherits");
        assert_eq!(
            prompt.on_started(meeting("standup", 7), true, continued),
            StartAction::None,
            "the declined instance is still muted after the re-join"
        );
    }

    #[test]
    fn fresh_meeting_after_cooldown_prompts_again() {
        let started = ago(600);
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true, started),
            StartAction::Prompt(_)
        ));
        assert_eq!(prompt.on_dismiss("teams", 7), DismissAction::HidePrompt);
        assert_eq!(
            prompt.on_ended(&anchor("standup", 7), None, started, ago(200)),
            EndAction::None
        );
        // Past the cooldown a later detection is a genuinely new meeting.
        let fresh = continue_or_start(prompt.last_ended.as_ref(), 7, ago(5));
        assert_ne!(fresh, started);
        assert!(fresh > started);
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true, fresh),
            StartAction::Prompt(_)
        ));
    }

    #[test]
    fn cooldown_expiry_is_instance_agnostic() {
        // A different process never continues a previous instance.
        let ended = EndedMeeting {
            process_id: 7,
            ended_at: ago(1),
            started_at: ago(100),
        };
        assert_ne!(continue_or_start(Some(&ended), 99, std::time::Instant::now()), ended.started_at);
    }

    #[test]
    fn ended_stops_the_session_recording_that_process() {
        let started = ago(60);
        let ended = anchor("standup", 7);
        let mut prompt = PromptState::default();
        // Not recording, or recording another process: silent.
        assert_eq!(
            prompt.on_ended(&ended, None, started, ago(1)),
            EndAction::None
        );
        assert_eq!(
            prompt.on_ended(&ended, Some(99), started, ago(1)),
            EndAction::None
        );
        // Recording THIS process: stop and finalize automatically (task 2.4).
        assert_eq!(
            prompt.on_ended(&ended, Some(7), started, ago(1)),
            EndAction::AutoStop
        );
    }

    #[test]
    fn stale_prompt_hides_before_autostop() {
        let started = ago(60);
        let ended = anchor("standup", 7);
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true, started),
            StartAction::Prompt(_)
        ));
        // A visible start prompt for the ended meeting wins the routing.
        assert_eq!(
            prompt.on_ended(&ended, Some(7), started, ago(1)),
            EndAction::HidePrompt
        );
    }

    #[test]
    fn dismissal_targets_only_the_visible_card() {
        let started = ago(10);
        let mut prompt = PromptState::default();
        assert!(matches!(
            prompt.on_started(meeting("standup", 7), true, started),
            StartAction::Prompt(_)
        ));
        // Wrong pid/provider: nothing dismisses, prompt stays.
        assert_eq!(prompt.on_dismiss("teams", 99), DismissAction::None);
        assert_eq!(prompt.on_dismiss("zoom", 7), DismissAction::None);
        assert!(prompt.active.is_some());
    }

    #[test]
    fn rejoin_cooldown_is_ninety_seconds() {
        assert_eq!(REJOIN_COOLDOWN, Duration::from_secs(90));
    }

    fn debounce_entry(started: bool, title: Option<&str>) -> super::DebounceEntry {
        super::DebounceEntry {
            state: super::DebounceState::default(),
            meeting_started_at: started.then(std::time::Instant::now),
            last_title: title.map(str::to_string),
        }
    }

    fn raw_window(pid: u32, title: &str, exe: Option<&str>) -> RawWindow {
        RawWindow {
            process_id: pid,
            window_title: title.to_string(),
            executable_name: exe.map(str::to_string),
        }
    }

    #[test]
    fn current_title_returns_the_live_confirmed_subject() {
        let mut state = MonitorState::default();
        state
            .debounce
            .insert(("teams", 7), debounce_entry(true, Some("  standup  ")));
        assert_eq!(state.current_title(7), Some("standup".to_string()));
    }

    #[test]
    fn current_title_ignores_unstarted_and_other_processes() {
        let mut state = MonitorState::default();
        // Confirmed subject, but the instance never crossed the threshold.
        state
            .debounce
            .insert(("teams", 7), debounce_entry(false, Some("standup")));
        assert_eq!(state.current_title(7), None);
        // A live instance on a different PID is not this process's.
        state
            .debounce
            .insert(("teams", 8), debounce_entry(true, Some("1:1")));
        assert_eq!(state.current_title(7), None);
        assert_eq!(state.current_title(8), Some("1:1".to_string()));
        assert_eq!(state.current_title(99), None);
    }

    #[test]
    fn current_title_rejects_whitespace_only_subject() {
        let mut state = MonitorState::default();
        state
            .debounce
            .insert(("teams", 7), debounce_entry(true, Some("   ")));
        assert_eq!(state.current_title(7), None);
    }

    #[test]
    fn clearing_state_drops_debounce_and_prompt() {
        let mut state = MonitorState::default();
        state
            .debounce
            .insert(("teams", 7), debounce_entry(true, Some("standup")));
        state.prompt.active = Some((meeting("standup", 7), ago(5)));
        assert!(state.clear(), "a visible prompt is reported for hiding");
        assert!(state.debounce.is_empty());
        assert!(state.prompt.active.is_none());
        assert!(!state.clear(), "nothing left to hide on a second clear");
    }

    #[test]
    fn one_shot_classification_accepts_ambiguous_subject() {
        let registry = ProviderRegistry::new();
        let candidates = vec![raw_window(
            7,
            "ms-teams.exe - test | Org | user@example.com | Microsoft Teams",
            Some("ms-teams.exe"),
        )];
        assert_eq!(
            classify_title(&registry, &candidates),
            Some("test".to_string())
        );
    }

    #[test]
    fn one_shot_classification_skips_known_views_and_unclassified() {
        let registry = ProviderRegistry::new();
        // A known static view is rejected by layer 2: no subject.
        let known = vec![raw_window(
            7,
            "ms-teams.exe - Calendar | Org | user@example.com | Microsoft Teams",
            Some("ms-teams.exe"),
        )];
        assert_eq!(classify_title(&registry, &known), None);
        // Unclaimed executable and unresolved image name: nothing to name.
        assert_eq!(
            classify_title(&registry, &[raw_window(7, "Anything", Some("notepad.exe"))]),
            None
        );
        assert_eq!(
            classify_title(&registry, &[raw_window(7, "Anything", None)]),
            None
        );
    }
}
