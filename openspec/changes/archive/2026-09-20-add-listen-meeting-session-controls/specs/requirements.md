# Requirements

## Functional Requirements

### FR-1: Running Process Discovery

- [ ] The backend SHALL expose a typed command that returns eligible, user-visible Windows processes for meeting capture.
- [ ] Each returned process SHALL include its PID, executable name, and non-empty window title.
- [ ] The command SHALL exclude the Kiword process and duplicate top-level window entries for the same PID.
- [ ] The Meeting screen SHALL request the process list when it opens and allow the user to refresh it.
- [ ] If no eligible process exists, the screen SHALL clearly state that a meeting application must be opened first and SHALL disable starting a meeting.

### FR-2: Session Command API

- [ ] The backend SHALL expose typed asynchronous commands for `start`, `pause`, `resume`, `stop`, `cancel`, and `get state`.
- [ ] Starting a Meeting session SHALL require a selected PID and invoke `SessionManager::start` with `SessionMode::Meeting`.
- [ ] The start command SHALL reject a missing, non-running, or ineligible PID before capture starts.
- [ ] The commands SHALL return descriptive errors when a session transition is invalid or capture cannot start.
- [ ] Every new Tauri command and payload type SHALL be registered for tauri-specta and generated into `handy_core/src/bindings.ts`.

### FR-3: Capture-Correct Pause and Resume

- [ ] Pausing SHALL stop both microphone and process-loopback input from entering the transcription pipeline.
- [ ] Resuming SHALL re-establish the same selected capture sources and restore the `Recording` state only after capture is active.
- [ ] A failed pause or resume SHALL leave the backend and UI in an accurate state and SHALL restore shortcuts when the session is terminated.
- [ ] Stopping from either Recording or Paused SHALL flush all audio accepted before the pause or stop, then persist the completed session.

### FR-4: Meeting Screen

- [ ] The Meeting navigation item SHALL render a dedicated feature module instead of the current placeholder.
- [ ] Before a session starts, the module SHALL show process selection, refresh, and a primary start action.
- [ ] While Recording, the module SHALL show the selected process and provide pause, stop, and cancel controls.
- [ ] While Paused, the module SHALL show resume, stop, and cancel controls.
- [ ] While Finalizing, controls that could create conflicting transitions SHALL be disabled and the user SHALL see a finalization status.
- [ ] When the session completes successfully, the module SHALL offer a direct route to History.
- [ ] All visible text SHALL use i18next. New Listen UI SHALL use the existing Kiword components and `kw-*` tokens.

### FR-5: State Synchronization and Errors

- [ ] The Meeting screen SHALL initialize from `get state` and subscribe to `listen-session-state-event`.
- [ ] The event payload SHALL include enough information to render the active mode and state consistently in the main window and status overlay.
- [ ] The frontend SHALL prevent duplicate action submissions while a session command is pending.
- [ ] Command failures SHALL be shown in the Meeting screen with localized, actionable feedback and SHALL not leave stale optimistic state.

### FR-6: Platform Boundaries

- [ ] The process discovery and Meeting start UI SHALL only be enabled on Windows builds where process-loopback capture is available.
- [ ] On unsupported platforms, the app SHALL present a localized unsupported-platform explanation rather than exposing a broken start control.

## User Scenarios

1. A user opens Teams, enters a call, opens Meeting in Kiword, selects the Teams window, and starts a meeting transcription. Kiword captures both the selected process and microphone, and the status overlay switches to Recording.
2. During an active meeting, a user pauses. Capture ceases, both the Meeting screen and overlay show Paused, and no paused-period audio is transcribed. The user resumes and capture continues for the same selected process.
3. A user ends a meeting. Kiword finalizes queued audio, stores the meeting, updates the interface to Done, and lets the user open History.
4. A user tries to start after the selected meeting application exits. Kiword refuses to start, explains that the target is no longer available, and allows refreshing the process list.
5. A user opens Meeting with no eligible application running. Kiword explains the prerequisite and keeps the start action disabled.

## Acceptance Criteria

- [ ] A Windows user can complete the full Meeting flow without invoking backend commands manually.
- [ ] Paused sessions do not ingest microphone or process-loopback audio.
- [ ] Stop from Recording and Paused persists all pre-stop audio that reached the pipeline.
- [ ] The generated bindings expose all session and process-discovery commands with no hand-edited generated code.
- [ ] The frontend remains type-safe and lint-clean, with no hardcoded JSX text or non-`kw-*` colors/radii in new Listen UI.
