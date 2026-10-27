# Requirements

## Functional Requirements

### FR-1: Active Source Ownership

- [x] An active Listen session SHALL retain the `SessionMode` supplied when it
  starts.
- [x] An active Meeting or Lecture session SHALL retain the selected
  process-loopback PID for the lifetime of that active session.
- [x] An active Dictation session SHALL permit no process-loopback PID because
  its source is microphone-only.
- [x] The stored PID SHALL be the same value successfully passed to
  `AudioCaptureEngine::start_process_capture` during startup.

### FR-2: Resume Readiness

- [x] Backend lifecycle logic SHALL be able to read the retained PID and mode
  from the active session without consulting the frontend or running process
  discovery again.
- [x] The retained PID SHALL remain available while the session is paused,
  finalizing, or otherwise remains active in `SessionManager`.
- [x] Source-track selection SHALL remain derivable from `SessionMode`:
  Meeting uses microphone and loopback, Lecture uses loopback, and Dictation
  uses microphone.

### FR-3: Lifecycle Safety

- [x] Starting a Meeting or Lecture session without a PID SHALL fail before an
  active session is installed.
- [x] If session startup fails after capture begins, no partially initialized
  active session or retained PID SHALL remain.
- [x] Cancelling a session SHALL remove the active session and its retained
  source metadata.
- [x] A completed session SHALL not reuse its retained PID for a later,
  separate session.

## User Scenarios

1. A user starts a Meeting session with a Teams PID. The active session retains
   that PID so a later resume operation can reconnect to Teams without asking
   the user to select it again.
2. A user starts Dictation. The active session records Dictation mode and has no
   process PID, because only microphone capture is applicable.
3. A Meeting startup fails after loopback capture starts but before microphone
   capture is available. Kiword stops capture and does not expose an active
   session with stale source metadata.
4. A user cancels a paused Meeting session, then starts another Meeting. The
   second session stores only its newly selected PID.

## Acceptance Criteria

- [x] `ActiveSession` contains optional process-loopback source metadata.
- [x] `SessionManager::start_with` writes the supplied PID when it installs the
  active session.
- [x] Source metadata is backend-owned and is not duplicated into a new
  frontend state or storage schema.
- [x] The focused
  `pause_resume_restarts_both_tracks_from_saved_pid` test proves a resumed
  Meeting uses the saved PID.
- [x] The focused `failed_resume_stays_paused` test proves failed reattachment
  does not report a false Recording state.
