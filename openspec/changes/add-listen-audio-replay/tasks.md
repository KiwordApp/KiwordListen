# Tasks

## 1. Recording capture (backend)

- [ ] 1.1 Add a pure-Rust FLAC encoder dependency to `handy_core/src-tauri/Cargo.toml` and verify `cargo check` succeeds in `handy_core/`
- [ ] 1.2 Add `listen/audio_recorder.rs`: a session-scoped worker thread that owns the output file and encoder, receives `AudioChunk`s, and writes them positioned by `capture_start_ms` (padding gaps with silence); verify with unit tests that the written sample count matches the session timeline across a gap
- [ ] 1.3 Wire the recorder into `session.rs::spawn_frame_pumps` (mixed output for mixed sessions, the single live pump otherwise), keeping one recorder per session so pause/resume epochs share it; verify `cargo check` and that the recorder is created only when `save_recordings` is on

## 2. Storage and commands (backend)

- [ ] 2.1 Add the `listen_audio` and `segment_highlights` tables to `storage.rs`'s `BASELINE_SCHEMA_SQL` (both `CREATE TABLE IF NOT EXISTS`) and verify an existing `listen.db` opens unchanged
- [ ] 2.2 Add storage accessors: save/get/delete a meeting's audio, set/clear/list a segment highlight; verify with unit tests, including that `delete_meeting` removes the audio row and file, and that deleting audio alone leaves the meeting, its segments, and its highlights intact
- [ ] 2.3 Expose the meeting's audio metadata (present, path, duration) to the frontend, add a command to delete the recording on its own, and add commands to toggle a segment highlight; run `bun run bindings:generate` in `handy_core/` and verify `src/bindings.ts` gains the new types/commands

## 3. Settings and retention (backend)

- [ ] 3.1 Add `save_recordings` (default on) and `retention_days` (default unlimited) to the Listen settings and verify the new fields appear in the regenerated `bindings.ts`
- [ ] 3.2 Implement the retention sweep at startup: delete recording files and `listen_audio` rows older than the window, leaving meetings intact; verify with a unit test that an expired recording is pruned and its meeting survives
- [ ] 3.3 Honor `save_recordings` at session start (no recorder, no file when off); verify with a unit test or a manual run

## 4. Playback component (frontend)

- [ ] 4.1 Add `src/listen/ui/components/ListenAudioPlayer.tsx` (native `<audio>`, `kw-*` tokens, imperative `seek(seconds)` and a time-update callback); verify `bunx tsc --noEmit` and `bun run lint` pass in `handy_core/`
- [ ] 4.2 Add a delete-recording action in the detail view that removes only the recording (leaving the meeting and its transcript), and hide playback once deleted; verify `bunx tsc --noEmit` and `bun run lint`

## 5. Transcript sync and follow-highlight (frontend)

- [ ] 5.1 In `HistoryModule.tsx`'s `RecordDetailView`, load the meeting's audio via `convertFileSrc(path, "asset")`, mount `ListenAudioPlayer`, and on line click `seek((seg.start_ms - started_at)/1000)` then play; verify the click plays the matching audio manually
- [ ] 5.2 Highlight the line whose time range contains the playback position and scroll it into view, clearing on pause/stop; verify `bunx tsc --noEmit` and `bun run lint`

## 6. Line highlights (frontend)

- [ ] 6.1 Add a mark/unmark control to each transcript line, show marked lines distinctly, and add a "highlights only" filter; verify marks persist across a reload and `bun run lint` passes

## 7. Internationalization

- [ ] 7.1 Add the new `listen.*` keys (playback, highlight, mark/filter, settings labels) to the locale files (`en` and `zh` at minimum) and verify `bun run check:translations` passes in `handy_core/`

## 8. Integration verification

- [ ] 8.1 End-to-end: record a session, stop it, open the detail view, play the audio, click a line to seek, confirm follow-highlight, mark a line, then delete the meeting and confirm its audio file is gone
- [ ] 8.2 End-to-end: import an audio file and confirm its meeting plays back the same way
- [ ] 8.3 Run `cargo check` and the relevant `cargo test` (listen modules) in `handy_core/`, plus `bunx tsc --noEmit` and `bun run lint`, and confirm all pass
- [ ] 8.4 End-to-end: delete a recording on its own and confirm the meeting, its transcript, and its highlights remain while the audio file is gone and playback is hidden

## Workflow follow-up

- Archive the change after the project's review requirements are satisfied, honoring the OpenSpec archive-order constraint (a MODIFIED/RENAMED delta needs its base spec archived first; this change is ADDED-only, so no base is required).
- Verify the archived result.
