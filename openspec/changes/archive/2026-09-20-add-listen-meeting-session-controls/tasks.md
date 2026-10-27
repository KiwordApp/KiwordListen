# Implementation Tasks

- [X] 1. Backend process discovery and command surface

  - [X] 1.1 Add a Windows process-discovery implementation and a specta-compatible `CaptureProcess` payload.
  - [X] 1.2 Filter hidden, title-less, duplicate, and self-process entries; add focused unit tests for filtering.
  - [X] 1.3 Add async Listen lifecycle commands and validate session mode and selected PID at the command boundary.
  - [X] 1.4 Register new commands and types/events in `lib.rs`, then run `bun run bindings:generate`.
- [X] 2. Capture-correct session lifecycle

  - [X] 2.1 Persist active session source metadata needed to resume capture.
  - [X] 2.2 Implement pause so no new microphone or loopback audio enters the pipeline.
  - [X] 2.3 Implement resume so both Meeting tracks restart before transitioning to Recording.
  - [X] 2.4 Ensure stop drains pre-pause and pre-stop audio, while cancel discards buffered audio and restores shortcuts.
  - [X] 2.5 Add focused tests using a fake capture engine for pause, resume failure, stop, and cancel paths.
- [X] 3. Meeting feature module

  - [X] 3.1 Add `MeetingModule` under `src/listen/features/meeting/` with process loading, selection, refresh, and preflight states.
  - [X] 3.2 Add recording, paused, finalizing, and done control states wired to generated commands.
  - [X] 3.3 Subscribe to `listen-session-state-event`, initialize from the state command, and prevent duplicate pending actions.
  - [X] 3.4 Replace the Meeting placeholder in `ListenApp` with the new module and provide History navigation after completion.
  - [X] 3.5 Add localized strings and accessible labels; use Kiword components and `kw-*` tokens exclusively.
- [X] 4. Verification

  - [X] 4.1 Run targeted Rust tests for Listen session and process discovery.
  - [X] 4.2 Run `bun run bindings:generate`, `bunx tsc --noEmit`, and `bun run lint` from `handy_core/`.
  - [X] 4.3 Perform a Windows manual test with a real meeting application: start, pause, resume, stop, and verify the saved session in History.
