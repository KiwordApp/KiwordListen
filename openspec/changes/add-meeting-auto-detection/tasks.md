# Implementation Tasks

- [x] 1. Provider framework (pure, cross-platform, unit-tested)
  - [x] 1.1 Create `src-tauri/src/adapters/meeting_detection/mod.rs`:
          `DetectedMeeting`, `MeetingProvider` trait (with default
          `query_user_identity` and default-noop `enrich_metadata`),
          `ProviderRegistry` (`inspect_all(exe, title, pid)`),
          `matches_any_executable(exe)` helper, the per-(provider,pid)
          `DebounceState` state machine (2-in → Started, 2-out → Ended),
          and the `SessionAnchor` type `(provider_id, process_id,
          meeting_title)`.
  - [x] 1.2 Create `providers/mod.rs` with `builtin_providers() ->
          Vec<Box<dyn MeetingProvider>>`; register Teams only.
  - [x] 1.3 Create `providers/teams.rs`: executable list
          `["ms-teams.exe", "teams.exe"]`; pure title parser per design
          (ends-with `| Microsoft Teams`, ≥3 pipe segments, one `@`
          segment); multi-language static-view data table (en, zh-CN,
          zh-TW, ja, ko, de, fr, es, pt, ru, it) for known-view rejection;
          three-layer classify fn `(exe, title) -> Outcome` where Outcome ∈
          {NotMeeting, KnownView, Ambiguous(meeting_title, user_identity)};
          returns `DetectedMeeting { meeting_title,
          user_identity: email }` for confirmed meetings.
  - [x] 1.4 Create `audio_probe.rs`: `AudioProbe` trait
          (`is_active(pid) -> bool`) + pure gate decision fn
          `decide(outcome, audio_active) -> Option<DetectedMeeting>`
          (KnownView ⇒ None; Ambiguous ⇒ audio must be true); audio probe
          is injected so tests need no OS.
  - [x] 1.5 Unit tests (`#[cfg(test)]` in the same modules): user-supplied
          samples (in-meeting vs Calendar), legacy/odd shapes, the view
          table in every shipped language, the layered gate (unknown view
          with/without audio), debounce transitions, SessionAnchor
          suppression (dismiss never re-raises while the anchor is current;
          end or subject change lifts it).
  - [x] 1.6 Validation: `cargo check` + `cargo test meeting_detection`
          in `handy_core/`.

- [x] 2. Windows monitor + events + suppression
  - [x] 2.1 In `src-tauri/src/listen/processes.rs`, widen
          `enumerate_windows` / `resolve_executable_names` to `pub(crate)`
          for reuse (behavior unchanged).
  - [x] 2.2 Create `meeting_detection/win_monitor.rs` (`#[cfg(windows)]`):
          tokio interval task (3 s) feeding registry + debounce; reads
          `auto_detect_meetings` setting each tick and skips everything
          when off; backend `PromptState { active: Option<DetectedMeeting>,
          suppressed: Option<SessionAnchor>, end_hint_dismissed: bool }`;
          emits `MeetingDetectedEvent` / `MeetingEndedEvent` (new specta
          structs); prompts only when session state is Idle.
  - [x] 2.3 Create `win_audio_probe.rs` (`#[cfg(windows)]`):
          `IAudioSessionManager2 → GetSessionEnumerator` +
          `IAudioSessionControl2::GetProcessId`; match any session whose
          PID is in the target process tree; failures ⇒ `false` (debug
          log). Wire it into the monitor's gate decision.
  - [x] 2.4 Meeting-end routing: on Ended, if the prompt is showing hide
          it; else if a session is active AND its capture-source PID equals
          the ended PID AND the anchor is not end-hint-dismissed →
          `status_overlay::show_meeting_end_hint(...)`; otherwise silent.
          Clear `suppressed`/`end_hint_dismissed` for the ended anchor.
  - [x] 2.5 Spawn the monitor from app setup in `lib.rs`; register the two
          new events in `collect_events!`.
  - [x] 2.6 Add `dismiss_meeting_prompt(provider_id, process_id)` command
          in `listen/commands.rs` (records suppression, hides prompt or
          end hint); register in the invoke handler list.
  - [x] 2.7 Validation: `cargo check`; `cargo test meeting_detection`.

- [x] 3. Status overlay prompt form
  - [x] 3.1 In `listen/status_overlay.rs`: replace the `EXPANDED` bool with
          a form enum (`Pill | Expanded | Prompt`); add
          `PROMPT_WIDTH/HEIGHT`; form-driven `dimensions()` +
          `reposition_bottom_center()`; implement
          `show_meeting_prompt` / `show_meeting_end_hint` /
          `hide_meeting_prompt`; ensure session state transitions
          (`set_session_state`) always clear the prompt form first
          (session wins).
  - [x] 3.2 Overlay bundle (`handy_core/src/listen/status-overlay/main.tsx`):
          subscribe `meetingDetectedEvent` / `meetingEndedEvent`; render
          the prompt card (app name + subject + optional identity) with
          `KiwordButton` primary "Start transcription" →
          `commands.startListenSession("meeting", process_id)` and
          secondary "Dismiss" → `commands.dismissMeetingPrompt(...)`.
          End-hint variant when a session is recording: [Stop & finalize]
          → `commands.stopListenSession()`; [Continue] →
          `commands.dismissMeetingPrompt(...)`; auto-hide on session state
          events.
  - [x] 3.3 Add i18n keys to overlay locales (en + zh-CN):
          `meeting_detected`, `start_transcription`, `dismiss`,
          `meeting_ended`, `stop_transcription`, `continue_recording`;
          keep all colors/radii on `kw-*` tokens.
  - [x] 3.4 Validation: `bun run bindings:generate` in `handy_core/`
          (events + command added), then `bunx tsc --noEmit`.

- [x] 4. Picker filter (Meetings view)
  - [x] 4.1 Add `CaptureProcessKind` enum (specta) + `kind` parameter to
          `list_listen_capture_processes` in `listen/commands.rs`;
          `Meeting` filters via `matches_any_executable`; update lib.rs
          registration.
  - [x] 4.2 `src/listen/features/meeting/MeetingModule.tsx`:
          `loadProcesses()` passes `Meeting` in meeting mode, `All` in
          lecture/dictation; keep empty-list state working; optional:
          pre-select the PID from `meetingDetectedEvent` when unset.
  - [x] 4.4 Re-run `bun run bindings:generate` (command signature changed);
          optional i18n hint key `listen.meeting.no_supported_apps`.
  - [x] 4.5 Validation: `bunx tsc --noEmit` + `bun run lint` on modified
          files.

- [x] 5. Detection settings toggle
  - [x] 5.1 Persist `auto_detect_meetings` (default true) via the existing
          Listen settings storage; expose to the monitor (read per tick).
  - [x] 5.2 Settings UI: toggle in the Listen settings page using
          `KiwordSettingContainer` / `KiwordSettingsGroup`; i18n key
          `listen.settings.auto_detect_meetings` (en + zh-CN) with a short
          description distinguishing it from the picker filter.
  - [x] 5.3 Validation: `bunx tsc --noEmit` + `bun run lint` on modified
          files.

- [x] 6. Final validation & acceptance
  - [x] 6.1 Full static pass in `handy_core/`: `cargo check`,
          `cargo test meeting_detection`, `bunx tsc --noEmit`,
          `bun run lint`.
  - [ ] 6.2 Manual scenarios (requirements): (a) join Teams meeting →
          prompt within ~6 s, Start begins a Meeting session with the
          Teams process; (b) Calendar/Chat produce no prompt; (c) Dismiss
          suppresses for the whole meeting even while polling continues;
          new meeting after it ends prompts again; (d) active session
          never gets interrupted by a start prompt; (e) hang up mid-
          recording → end hint appears within ~6 s; Stop finalizes via
          the normal flow, Continue keeps recording without further
          hints; (f) picker shows only supported apps in Meeting mode;
          (g) non-English Teams UI in a static view (e.g. French
          "Discussions") → no prompt; real meeting with audio → prompt;
          (h) toggle off → no prompts within one tick, toggle on →
          detection resumes.
  - [ ] 6.3 Archive spec via `verify-archive` skill on approval.
