# Technical Design

## Architecture

### Module layout (backend, `handy_core/src-tauri`)

Meeting detection is a platform capability, so it lives in the existing
**adapters** layer (same tier as `win_loopback.rs` / `win_uia_observer.rs`);
the pure per-app classification is isolated so it is trivially testable and
extensible.

```
src-tauri/src/adapters/
  mod.rs                        (existing; add re-exports)
  meeting_detection/
    mod.rs                      // MeetingProvider trait, DetectedMeeting,
                                // ProviderRegistry, DebounceState,
                                // SessionAnchor — cross-platform + unit-tested
    providers/
      mod.rs                    // builtin_providers() -> Vec<Box<dyn MeetingProvider>>
      teams.rs                  // TeamsProvider: title parser + multilang
                                // view table (pure)
    audio_probe.rs              // trait AudioProbe { fn is_active(pid) -> bool }
                                // + pure gate decision fn (unit-tested)
    win_monitor.rs              // #[cfg(windows)] polling monitor (tokio task)
    win_audio_probe.rs          // #[cfg(windows)] IAudioSessionManager2 impl
```

### Data flow

```
tokio interval task (win_monitor, 3 s)
  └─ processes::enumerate_windows() + resolve_executable_names()   [reused, made pub(crate)]
       └─ for each (exe, title, pid): registry.inspect(exe, title)
            └─ DebounceState per (provider_id, pid): 2-in → Started, 2-out → Ended
                 ├─ Started → if session Idle && not suppressed →
                 │     status_overlay::show_meeting_prompt(...)
                 │     MeetingDetectedEvent.emit(app)
                 └─ Ended  → status_overlay::hide_meeting_prompt_if_prompting()
                              MeetingEndedEvent.emit(app)
```

### MeetingProvider trait (the extension point, FR8)

```rust
/// Result of one provider inspection of a candidate window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedMeeting {
    pub provider_id: &'static str,     // "teams"
    pub process_id: u32,
    pub meeting_title: String,         // "test"
    pub user_identity: Option<String>, // "kevin.cheng@robzo.ai"
}

pub trait MeetingProvider: Send + Sync {
    /// Stable id, used in events and suppression keys.
    fn id(&self) -> &'static str;
    /// Lowercase executable names this provider claims (e.g. ["ms-teams.exe"]).
    fn executable_names(&self) -> &[&str];
    /// Pure classifier: Some(DetectedMeeting) iff this window is IN a meeting.
    /// Must not touch the OS — callers unit-test it with raw strings.
    fn inspect(&self, executable: &str, window_title: &str, pid: u32)
        -> Option<DetectedMeeting>;
    /// Optional async identity probe (future UIA use). Default: None.
    async fn query_user_identity(&self, _pid: u32) -> Option<String> { None }
    /// Optional async metadata enrichment hook (future calendar/contacts
    /// integration): may fill `meeting.enriched` (attendees, agenda, …).
    /// Default no-op keeps v1 free of any calendar dependency.
    async fn enrich_metadata(&self, _meeting: &mut DetectedMeeting) {}
}
```

Adding Zoom later = one `providers/zoom.rs` + one line in
`builtin_providers()`. Monitor, overlay, picker and events need zero changes.

### Detection pipeline (layered precision, localization-safe)

Ordered so that each layer can only *reduce* false positives, and an
uncovered language can never cause a popup storm:

1. **Hard anchors (locale-independent)**: `executable ∈ {ms-teams.exe,
   teams.exe}` AND title ends with `| Microsoft Teams` (brand suffix never
   localizes) AND ≥ 3 `|`-separated segments AND exactly one segment
   contains `@` (the signed-in account).
2. **Known-view rejection (multi-language data table)**: the context
   segment (first) is looked up in a localized static-view table —
   en, zh-CN, zh-TW, ja, ko, de, fr, es, pt, ru, it (`Calendar/日历/暦/
   カレンダー/Kalender/Calendrier/Calendario/Календарь/일정…`, likewise
   Chat/Calls/Communities/Voicemail/Activity/Settings). A hit ⇒ NOT a
   meeting, audio probe not even needed. The table is plain string data in
   `providers/teams.rs`; adding a language is one line.
3. **Audio corroboration gate (unknown context)**: a context outside the
   table may be a meeting subject OR an uncovered localized view name —
   title alone cannot tell. Gate on **audio session presence**: probe
   whether the meeting process tree owns an active audio render session via
   `IAudioSessionManager2 → GetSessionEnumerator` +
   `IAudioSessionControl2::GetProcessId` (read-only session enumeration,
   no capture attachment, negligible cost; walk the same process-tree
   definition the loopback capture uses). Audio active ⇒ in-meeting;
   silent ⇒ not.
4. **Debounce** (FR3): 2 positive polls @ 3 s ⇒ started (~6 s); 2 negative
   polls ⇒ ended. Notification sounds are shorter than the debounce window
   and cannot sustain a false positive.
5. **Future layer (not in v1)**: `query_user_identity` / `confirm_meeting`
   UIA probe for providers with weak titles (Zoom).

Why this is structurally sound: a false positive now requires an unknown-
language static view name **and** an active meeting-audio session on the
process simultaneously — the audio gate fails first. A false negative
(audio-less meeting, e.g. "don't join audio") merely skips the prompt; the
manual picker path always remains, and such a meeting would have no
loopback audio to transcribe anyway.

Rejected alternatives, for the record:

- **Window class**: new Teams is Chromium; meeting and chat windows share
  `Chrome_WidgetWin_1` — zero discriminating power.
- **Capture-stream activity**: requires a session already attached; the
  `IAudioSessionControl2` presence probe needs none and works pre-recording.
- **Calendar integration / OCR / hotkeys**: permissions, complexity,
  fragility (see Non-Goals).

## Data Model

### New specta events (register in `lib.rs` `collect_events!`)

```rust
pub struct MeetingDetectedEvent {
    pub provider_id: String,       // "teams"
    pub process_id: u32,
    pub meeting_title: String,
    pub app_display_name: String,  // i18n-agnostic, e.g. "Microsoft Teams"
    pub user_identity: Option<String>,
}

pub struct MeetingEndedEvent {
    pub provider_id: String,
    pub process_id: u32,
}
```

### New / changed commands (`listen/commands.rs`, `#[specta::specta]`)

- `list_listen_capture_processes(kind: CaptureProcessKind)` — **adds one
  parameter**; `enum CaptureProcessKind { All, Meeting }` (specta type).
  `Meeting` filters via `registry::matches_any_executable(exe)`.
  Lecture/Dictation callers pass `All` (or `undefined` from TS).
- `dismiss_meeting_prompt(provider_id: String, process_id: u32)` — records
  suppression for the current (pid, title) meeting and hides the prompt form.

### SessionAnchor: the anti-disturb state machine

Every detection produces an **anchor** `(provider_id, process_id,
meeting_title)` — the unit of identity for prompts and suppression:

- Debounce state is tracked per `(provider_id, pid)`; the anchor materializes
  when a meeting is confirmed (Started).
- Dismiss ⇒ `suppressed = Some(anchor)`: while that anchor stays the current
  detection, it is **never** prompted again — the poller may see the meeting
  on every tick, it just does not re-raise.
- Anchor exit conditions (any lifts suppression): meeting ends (2 negative
  polls / process exit) or `meeting_title` changes (rejoining another
  meeting = a new anchor = fresh prompt).
- Deliberately NOT using HWND: Teams recreates top-level windows (e.g.
  popping the meeting out), which would orphan an HWND-keyed suppression;
  PID + subject survives that.
- Priority rules (backend-owned, single source of truth in
  `win_monitor` + `status_overlay`): prompts fire only when the session
  state is `Idle`; any `SessionState` transition overrides the prompt form
  (non-Idle clears the prompt and shows the Pill; Idle/Done hide as today).

### Detection settings toggle (FR12)

`auto_detect_meetings` (bool, **default true**) persisted through the
existing Listen settings storage. The monitor reads it on every tick:

- off ⇒ skip enumeration/polling entirely (zero overhead, no prompts, no
  end hints); takes effect on the next tick, no restart.
- The Meeting picker filter (FR8) is independent of the toggle and always
  applies.
- Settings UI: Listen settings page, `KiwordSettingContainer` /
  `KiwordSettingsGroup` toggle, i18n key
  `listen.settings.auto_detect_meetings` (en + zh-CN).

### Meeting end during an active session (lifecycle close)

`MeetingEndedEvent { provider_id, process_id }` carries the ended anchor's
PID. The monitor consults the current session state:

```
Ended(provider, pid) ─┬─ prompt showing?            → hide prompt (FR6)
                      ├─ session active AND session source pid == pid
                      │    → status_overlay::show_meeting_end_hint(...)
                      │      (reuses the Prompt form; copy + actions differ)
                      └─ otherwise                 → silent
```

- The end hint reuses the same prompt **form** and window sizing; only the
  copy and buttons differ: [Stop & finalize] → existing
  `stop_listen_session` flow; [Continue] → hide hint only. No auto-stop,
  ever (recording is user-owned).
- [Continue] marks the anchor as end-hint-dismissed so polling cannot
  re-raise the hint; a subsequent rejoin (new anchor) behaves normally.
- Matching on the session's capture-source PID prevents unrelated meetings
  (a second Teams window, another app) from interrupting an ongoing session.

## Overlay prompt form (status_overlay.rs + overlay bundle)

- New constant `PROMPT_WIDTH = 360.0`, `PROMPT_HEIGHT = 120.0`; window form
  tracked by a `static FORM: AtomicU8` (`Pill | Expanded | Prompt`) replacing
  the current `EXPANDED` bool; `dimensions(form)` and
  `reposition_bottom_center` become form-driven (bottom-center anchoring
  unchanged, prompt grows upward like Expanded).
- `show_meeting_prompt(app, meeting)` / `hide_meeting_prompt(app)` resize +
  show/hide the window; both are invoked from `win_monitor` only.
- Overlay frontend (`handy_core/src/listen/status-overlay/main.tsx`):
  listens to `meetingDetectedEvent` / `meetingEndedEvent`; when prompting it
  renders a card: detected line (`app_display_name` + `meeting_title` +
  optional `user_identity`) and two `KiwordButton`s — primary
  `Start transcription` → `commands.startListenSession("meeting",
  process_id)`; secondary `Dismiss` → `commands.dismissMeetingPrompt(...)`.
  When a `meetingEndedEvent` arrives while a session is recording, the same
  card renders the end-hint variant: [Stop & finalize] →
  `commands.stopListenSession()` (existing command), [Continue] →
  `commands.dismissMeetingPrompt(...)` (hides the hint; the backend marks
  the anchor so the hint cannot re-raise). Backend passes the session
  source PID in the end hint payload, so the frontend can gate rendering on
  `sessionState !== Idle` regardless of event ordering.
- The window is already `.focusable(false)` + `accept_first_mouse(true)` —
  clicks work without stealing focus from the meeting.
- Existing session Pill / Expanded rendering and all caption logic untouched.

## Picker filter (MeetingModule)

- `MeetingModule.tsx` `loadProcesses()` calls
  `commands.listListenCaptureProcesses(kind)` with `Meeting` in meeting mode,
  `All` in lecture/dictation (existing `<select>` and refresh button keep
  working; empty list shows the existing "no apps" state plus hint).
- Optional nicety: subscribe `meetingDetectedEvent` and pre-select the
  detected PID when the picker is unset.

## API / Binding Changes

- Two new events + one new enum param + one new command → **requires**
  `bun run bindings:generate` from `handy_core/` after Rust changes.
- No changes to `start_listen_session` / session state machine.

## i18n Keys

| Key | Locale values |
|---|---|
| `listen.status_overlay.meeting_detected` | "Meeting detected" / "检测到会议" |
| `listen.status_overlay.start_transcription` | "Start transcription" / "开始转写" |
| `listen.status_overlay.dismiss` | "Dismiss" / "忽略" |
| `listen.status_overlay.meeting_ended` | "Meeting ended" / "会议已结束" |
| `listen.status_overlay.stop_transcription` | "Stop & finalize" / "结束转写" |
| `listen.status_overlay.continue_recording` | "Continue" / "继续录音" |
| `listen.settings.auto_detect_meetings` | "Detect meetings automatically" / "自动检测会议" |
| `listen.meeting.no_supported_apps` (optional hint) | "No supported meeting app detected" / "未检测到受支持的会议应用" |

Overlay locale files live beside the overlay bundle (same pattern as
`listen.status_overlay.*` keys today).

## Testing

- Pure unit tests (`cargo test meeting_detection`): Teams parser against the
  user's real samples (`test | Fluxink … | Microsoft Teams`,
  `Calendar | Fluxink … | Microsoft Teams`), legacy-title shapes,
  the multi-language view table (each shipped language), the layered gate
  decision function (known view / unknown view with and without audio),
  debounce transitions (2-in/2-out), SessionAnchor
  suppression (dismiss never re-raises; end/subject-change lifts it),
  end-hint routing (session source PID match vs unrelated meeting).
- Frontend: `bunx tsc --noEmit` + `bun run lint`; manual scenarios FR4–FR11.

## Risks / Mitigations

1. **Teams changes its title format** → anchors + structure check are
   data-driven in one provider file; fallback is graceful (no prompt, picker
   still manual). Detection failure never breaks existing flows.
2. **Meeting subject happens to equal a view name** ("Calendar" meeting) →
   rare; user can still start manually from the picker. Future UIA
   `confirm_meeting` layer resolves it.
3. **Prompt vs Expanded race** (user expanded overlay right as session
   ends/prompt shows) → single `FORM` static + backend-owned transitions;
   session state machine remains the highest-priority writer.
4. **Multi-PID Teams processes** (new Teams spawns helpers) → we classify
   only top-level visible windows, so helper processes without meeting-title
   windows never match; debounce keys on (provider, pid).
5. **Hang-up while recording** → title reverts to a view name (or process
   exits) and the debounced end fires within ~6 s; if loopback capture of a
   dead PID errors first, the existing session error handling already
   surfaces it. The end hint is best-effort UX — its failure never blocks
   the manual stop path.
6. **Meeting subject changes mid-call** (user renames / rejoin with same
   subject) → title change creates a new anchor; worst case one extra
   prompt after a rename, suppressed again on dismiss.
7. **Audio probe caveats** → (a) new Teams may render audio in child
   processes: the probe walks the process tree (same definition as loopback
   capture); (b) a meeting joined without audio has no render session: the
   prompt is skipped (false negative by design — loopback would be silent
   anyway), manual start still works; (c) session enumeration can fail on
   exotic audio devices → treat as "no audio" and rely on the localized
   table + manual path; log at debug level.
8. **Notification-sound false positive** (unknown-language view + a
   notification ding) → notification sounds last 1–2 s while the debounce
   needs 2 consecutive positive polls ~6 s apart — structurally filtered.
9. **Toggle-off expectation mismatch** (user disables but sees the picker
   still filtered) → picker filtering is a list-hygiene feature, not
   detection; document the distinction in the setting's i18n description.
