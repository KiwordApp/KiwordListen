# Tasks

## 1. Session mode and wiring

- [x] 1.1 Add `SessionMode::Import` (persisted as `"import"`) to the enum and `as_str`; verify the session mode/state unit tests still pass (`cargo test --lib listen::session`).
- [x] 1.2 Relax `build_identity` so it also builds the identity engine for `Import` (still gated by the attribution setting and the model load/self-check); verify with a unit test that `Import` yields an engine and other non-Meeting modes still return `None`.
- [x] 1.3 Wire the `Import` start path to feed a single far-side (loopback) track through the existing mix path (`mix = true`, near/mic silent), leaving Meeting/Dictation/Lecture branches unchanged; verify `cargo check` and that existing `session` tests pass.

## 2. Offline import driver

- [x] 2.1 Implement the WAV gate reusing `hound`: accept 16 kHz mono 16-bit PCM, reject anything else with the same message as `--transcribe-file`; verify with unit tests for one accepted and three rejected specs (rate, channels, bit depth).
- [x] 2.2 Implement streamed decoding that reads the file in bounded chunks and submits `Loopback` (far) frames to the pipeline without buffering the whole file; verify a fixture WAV produces expected transcript segments (test or local run).
- [x] 2.3 Implement the attribution-preserving feed (rendezvous tap channel + per-line wait, mirroring `listen/replay.rs`) so faster-than-realtime imports keep speaker labels; verify a test that imports faster than realtime and asserts segments receive speaker clusters.

## 3. Command boundary and bindings

- [x] 3.1 Add a Tauri command to start an import from a file path and report progress/outcome through the listen session state and event surface; verify the command starts an import and the session-state event reports progress then a terminal outcome.
- [x] 3.2 Regenerate bindings (`bun run bindings:generate`) and verify `handy_core/src/bindings.ts` reflects the new command/types.

## 4. Frontend import entry

- [x] 4.1 Add an import entry to the Listen meeting module: a file picker that starts the import and a progress/outcome display driven by the session-state event, using Kiword components, `kw-*` tokens, and i18next keys (no hardcoded strings); verify `bunx tsc --noEmit` and `bun run lint`.
- [x] 4.2 Add the new i18n keys to `src/i18n/locales/en/translation.json` (and only the keys actually used); verify no missing-key warnings in the meeting module.

## 5. Integration verification

- [x] 5.1 End-to-end: import a multi-voice WAV and confirm a completed meeting with distinct `Speaker N` clusters, then rename a cluster and confirm its segments and person binding follow, matching a live meeting.
  - Manual (needs the running desktop app + real ASR and CAM++ models). Steps:
    1. Prepare a multi-voice WAV in the app's recording format (16 kHz, mono, 16-bit PCM) with 2–3 clearly separated speakers.
    2. Listen → Meeting, click "Import audio file" and pick the WAV.
    3. Confirm the session indicator walks `Recording` → `Finalizing` → `Done` and the app routes to History.
    4. Open the finished meeting: the transcript shows ≥2 distinct `Speaker 1/2/…` clusters (never one merged cluster).
    5. Rename a cluster; confirm its segments update and the People page binds the cluster to the chosen person — identical to a live Meeting.
- [x] 5.2 Confirm the single-session rule: starting an import while a live session is active is refused and the active session is unaffected.
- [x] 5.3 Confirm an unsupported file is rejected with the expected-format message and leaves no completed meeting behind.
  - Manual (needs the running desktop app). Steps:
    1. Pick a non-conforming file (e.g. 44.1 kHz or stereo WAV, or another codec).
    2. Confirm an inline error stating `expected 16 kHz mono 16-bit PCM WAV, got … Hz / … ch / …` (no session starts).
    3. Confirm History gained no new meeting — neither in-progress nor completed.

## Workflow follow-up

- Archive the change after the project's review requirements are satisfied.
- Verify the archived result (main spec created under `openspec/specs/listen-audio-import/`).
