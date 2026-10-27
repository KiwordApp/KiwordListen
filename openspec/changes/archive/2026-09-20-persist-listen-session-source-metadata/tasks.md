# Implementation Tasks

- [x] 1. Model active capture sources
  - [x] 1.1 Add `process_id: Option<u32>` to the private `ActiveSession`
    model.
  - [x] 1.2 Document that `SessionMode` defines track topology and
    `process_id` identifies only a loopback target.

- [x] 2. Preserve startup metadata
  - [x] 2.1 Thread `process_id` from `SessionManager::start` through
    `start_with`.
  - [x] 2.2 Store the validated PID when `start_with` installs the active
    session.
  - [x] 2.3 Preserve `None` for microphone-only Dictation sessions.

- [x] 3. Protect lifecycle invariants
  - [x] 3.1 Reject missing PIDs before creating Meeting or Lecture capture.
  - [x] 3.2 Roll capture back without installing source metadata on startup
    failure or concurrent-start loss.
  - [x] 3.3 Remove source metadata with the active session on cancellation.

- [x] 4. Verify
  - [x] 4.1 Exercise Meeting, Lecture, and Dictation startup paths in focused
    session tests.
  - [x] 4.2 Confirm paused/resumed lifecycle logic reads the retained source
    metadata rather than frontend state.
  - [x] 4.3 Record the accepted implementation evidence in this retrospective
    specification and link it to the archived parent change.
