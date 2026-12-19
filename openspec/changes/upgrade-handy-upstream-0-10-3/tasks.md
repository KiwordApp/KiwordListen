# Tasks

## 1. Sync upstream v0.10.3 into the shared layers

- [x] 1.1 Merge upstream v0.10.3 into `handy_core/**` (new transcriber engine +
  supervisor, `audio_toolkit/audio/decode.rs`, notices, onboarding rewrite,
  `managers/transcription_jobs.rs`) and verify the merged tree builds with
  `cargo check --manifest-path src-tauri/Cargo.toml` finishing with warnings only
- [x] 1.2 Hand-merge the shared entry/config files that both branches touched
  (`package.json`, `Cargo.toml`/`Cargo.lock`, `build.rs`, `lib.rs`, `tray.rs`,
  `managers/audio.rs`, `tauri.conf.json`, `src/App.tsx`, `src/bindings.ts`,
  `bun.lock`, `main.tsx`) and verify the app entry still renders `<ListenApp/>`
  and `bunx tsc --noEmit` passes
- [x] 1.3 Preserve the Listen business and adapter directories through the merge
  (`src/listen/**`, `handy_core/src-tauri/src/listen/**`,
  `handy_core/src-tauri/src/adapters/**`, `server/**`) and verify
  `cargo check` still compiles those modules and `bun run lint` reports no new
  errors

## 2. Decoder-backed import backend

- [x] 2.1 Rewrite `listen/import.rs` `decode_import` to call
  `crate::audio_toolkit::decode_audio_file` and reject an empty/no-audio result
  with a clear message; verify the decoder-accepts and empty-audio-rejects unit
  tests pass via `cargo test --manifest-path src-tauri/Cargo.toml import`
- [x] 2.2 Replace the WAV chunk reader with `feed_import(samples: Vec<f32>, tx)`
  that slices the decoded stream by the capture frame size and derives
  `capture_start_ms` from the slice index; verify the frame-timing unit tests
  pass
- [x] 2.3 Make `listen/session.rs` `start_import` decode before start
  (`let samples = super::import::decode_import(path)?;` then
  `feed_import(samples, &sender)`) so an undecodable file is rejected before a
  session exists; verify no meeting row is created for a rejected file
- [x] 2.4 Remove the WAV-only path (`open_import_wav`, `ensure_import_format`,
  `hound` read) and update the `listen/commands.rs` doc comment without changing
  the Tauri command signature; verify `cargo check` passes and that
  `src/bindings.ts` needs no regeneration (signature unchanged)

## 3. Frontend: one import flow for both entry points

- [x] 3.1 Broaden the picker filter in `MeetingModule.tsx` (`IMPORT_EXTENSIONS`
  to the shared decoder's audio/video set) and route both the picker and the
  drop hand-off through `runImport(path)` /
  `startListenImportSession`; verify picking a supported file starts a Listen
  import and an unsupported file surfaces the shared decoder error
- [x] 3.2 Add the drop hand-off in `MeetingModule.tsx` (`pendingImportPath` /
  `onImportPathConsumed` props consumed once, mirroring `openMeetingId`) and
  make it not start while a session is active; verify a drop switches to the
  meeting module and starts exactly one import, and a drop during an active
  session does not start a second one

## 4. Listen-owned drop overlay

- [x] 4.1 Add `src/listen/ui/components/ListenDropOverlay.tsx` using `kw-*`
  tokens and i18n copy (no Handy colour variables, no Handy target); verify it
  compiles under `bunx tsc --noEmit` and shows the drop title/description from
  i18n while a file is dragged over the window

## 5. Shell wiring

- [x] 5.1 Wire `ListenApp.tsx`: pass `pendingImportPath` /
  `onImportPathConsumed` into `MeetingModule` and replace the mounted
  `<FileDropOverlay onDropped={showHistory}/>` with
  `<ListenDropOverlay onFiles={handleDropped}/>` where `handleDropped` takes
  `paths[0]` and sets `pendingImportPath`; verify the shell no longer mounts
  upstream's `FileDropOverlay` and `bunx tsc --noEmit` passes

## 6. Translations

- [x] 6.1 Add the import/drop keys (`import`, `importFilter`, `importDropTitle`,
  `importDropDescription`, `importError`) to the `en` and `zh` locale files;
  verify the keys resolve at runtime and the `en`/`zh` trees stay key-consistent
  for these entries (the branch-wide `check:translations` gap is pre-existing
  and out of scope)

## 7. Verification

- [x] 7.1 Run `cargo check --manifest-path src-tauri/Cargo.toml` and confirm it
  finishes with warnings only (7m35s, exit 0)
- [x] 7.2 Run `bunx tsc --noEmit` and `bun run lint` inside `handy_core/` and
  confirm both pass
- [x] 7.3 Manual end-to-end: drop a supported mp4 onto the window and pick an
  mp3 from the meeting module; confirm each lands as a Listen meeting with
  `Speaker N` clustering and appears in history

## Workflow follow-up

- Archive the prerequisite change `add-listen-audio-import` first: this delta
  modifies/renames `listen-audio-import`, and archive refuses a delta whose
  target main spec does not exist yet.
- Then archive `upgrade-handy-upstream-0-10-3` after review.
- Decide the outstanding merge leftover: whether to delete the now-unmounted
  upstream `handy_core/src/components/FileDropOverlay.tsx` (kept by default to
  avoid re-conflicting future merges).
