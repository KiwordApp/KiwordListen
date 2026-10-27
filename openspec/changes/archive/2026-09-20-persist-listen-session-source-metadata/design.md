# Technical Design: Persist Listen Session Source Metadata

## Architecture

The source metadata belongs to the existing `SessionManager` state:

```text
start(mode, process_id)
  -> start_with(mode, process_id, ...)
  -> ActiveSession { mode, process_id, ... }
  -> later lifecycle operations read the active session
```

`SessionMode` remains the authoritative description of capture topology. The
optional `process_id` identifies the loopback target only for Meeting and
Lecture modes.

## Data Model

Extend the private active-session model:

```rust
struct ActiveSession {
    mode: SessionMode,
    state: SessionState,
    started_at: i64,
    process_id: Option<u32>,
    // Existing pipeline, task, segment, and observer fields.
}
```

Invariants:

| Mode | `process_id` | Capture sources |
| --- | --- | --- |
| `Meeting` | `Some(pid)` | Process loopback and microphone |
| `Lecture` | `Some(pid)` | Process loopback |
| `Dictation` | `None` | Microphone |

The PID is intentionally not written to the meetings database. It is valid
only while a capture session is active and is not meaningful for historical
records after the target application exits.

## Lifecycle

1. `start_with` validates that loopback modes receive a PID before starting
   capture.
2. After the capture engine and pipeline are initialized, `start_with` installs
   `ActiveSession` with the original `mode` and `process_id`.
3. Pause and resume operations use the active session's retained metadata. They
   do not depend on frontend memory or a fresh process enumeration.
4. Stop retains the metadata only until finalization completes. Cancel removes
   the whole active session immediately.
5. A failed startup rolls capture back before an active session is inserted.

## API Changes

No public API or storage-schema change is required.

- `SessionManager::start` and its internal `start_with` helper continue to
  accept `process_id: Option<u32>`.
- `ActiveSession::process_id` is private backend state.
- Tauri commands, tauri-specta bindings, and event payloads are unchanged by
  this task.

## Error Handling

- Missing PID for a loopback mode returns an error before an active session is
  created.
- A microphone-start failure stops an already-started loopback capture and
  returns the underlying error.
- A concurrent-start race stops newly created capture and never replaces the
  pre-existing active session or its metadata.

## Verification

Verify the following through focused `SessionManager` tests:

- Meeting and Lecture cannot start without a PID.
- Dictation starts without a PID.
- A successful Meeting/Lecture startup retains the selected PID.
- A failed startup and a cancelled session do not retain an active PID.

## Implementation Evidence

The accepted implementation is in
`handy_core/src-tauri/src/listen/session.rs`:

- `ActiveSession::process_id` stores the optional loopback PID.
- `SessionManager::start_with` validates and installs the PID with the active
  session.
- `SessionManager::resume_with` reads `active.process_id` before recreating
  process-loopback capture.
- `pause_resume_restarts_both_tracks_from_saved_pid` verifies that a resumed
  Meeting restarts capture with the original PID.
- `failed_resume_stays_paused` verifies that a failed restart does not
  transition the session to Recording.
