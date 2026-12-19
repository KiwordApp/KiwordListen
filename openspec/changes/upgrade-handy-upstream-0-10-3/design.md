# Design

## Context

See proposal.md - Why. Relevant current state (worktree
`upgrade-handy-upstream-0.10.3`):

- Listen business code lives outside `handy_core`: the frontend at repo-root
  `src/listen/**` (aliased `@listen/*`), the backend at
  `handy_core/src-tauri/src/listen/**`. Upstream's own frontend is
  `handy_core/src/**` (aliased `@/*`). The repo root is a bun workspace whose
  only package is `handy_core`; `bunx tsc`/`bun run lint`/`cargo` run inside
  `handy_core/`.
- Upstream v0.10.3 adds `audio_toolkit/audio/decode.rs`
  (`decode_audio_file(&Path) -> Result<Vec<f32>>`, symphonia + libopus; downmixes
  to mono and resamples to `WHISPER_SAMPLE_RATE` = 16 kHz), re-exported as
  `crate::audio_toolkit::decode_audio_file`. It also adds
  `managers/transcription_jobs.rs` and a `FileDropOverlay` component that runs
  window drag-drop through `transcribeFiles()` into Handy's own
  `transcription_history`.
- Listen's import (`listen/import.rs`) previously read the file itself and
  accepted only 16 kHz mono 16-bit PCM WAV (`open_import_wav` + `hound`),
  rejecting everything else with an expected-format message.
- Listen's session is driven by the shared external pipeline; import feeds the
  file as a single far-side (loopback) track, so the existing side-tap and voice
  clustering yield `Speaker N` under faster-than-realtime feeding.
- The kiword shell (`handy_core/src/App.tsx`) renders `<ListenApp/>` as the whole
  UI, so an upstream component that is not referenced from the shell never runs.

## Goals / Non-Goals

**Goals:**

- One import flow for both entry points (picker and window drag-drop), landing in
  a Listen meeting with speaker attribution.
- Accept the common audio/video containers by reusing the upstream decoder
  already brought in by the merge, with no new dependency.
- Keep the upstream-merge surface (shared files) intact so future upstream
  merges stay clean.

**Non-Goals:**

- Streaming/chunked decode (the shared decoder returns the whole file).
- Multi-file sessions (one file per session).
- Changing Handy's own Settings → History → "Transcribe file" flow.
- Localizing the new keys beyond the locales this branch already maintains.

## Decisions

### Decision: Unify both file paths into Listen import
Window drag-drop and the meeting picker both call `startListenImportSession`
(a single backend entry, `MeetingModule.runImport`). Upstream's drop path writes
to Handy `transcription_history`, which Listen never reads, so a dropped file
would "vanish". Routing both through import gives one behavior and speaker labels.

*Alternative:* keep upstream's `FileDropOverlay` for drag-drop and Listen import
for the picker - rejected (two behaviors for the same user action; a drop would
not appear in Listen).

### Decision: Replace the WAV-only gate with the shared decoder
`decode_import` calls `decode_audio_file` and rejects an empty result; the WAV
validation, `hound` read path, and `open_import_wav` are removed. Decoding happens
in `start_import` before the session starts, so an undecodable file is rejected
up front and leaves no meeting behind (same guarantee the WAV gate gave).

*Alternative:* keep the `hound` gate and add codecs by hand - rejected (duplicates
work the merge already provides, and adds dependencies).

### Decision: A Listen-owned drop overlay
Add `ListenDropOverlay` (kw tokens, i18n) rather than reuse upstream's
`FileDropOverlay` (Handy colour variables, `HandyHand` icon, Handy history
target). The shell sets a one-shot `pendingImportPath`, switches to the meeting
module, and the module consumes it once - mirroring the existing `openMeetingId`
hand-off History already uses.

*Alternative:* reuse `FileDropOverlay` with an injected callback - rejected (it
would still carry Handy's legacy styling and copy).

### Decision: One file per drop
A session transcribes one file, so `handleDropped` takes `paths[0]`; extra
dropped files are ignored. A drop while a session is active is consumed but not
started (the backend single-session rule would reject it anyway).

## Risks / Trade-offs

- [Whole-file decode in memory] → `decode_audio_file` returns all samples at once
  (a one-hour 16 kHz mono f32 file is on the order of hundreds of MB). Accepted
  for this change: it matches how upstream already transcribes files, and the
  streaming/chunked decode it would need is a separate, larger change. Note the
  previous WAV path streamed in bounded chunks, so peak memory rises for long
  inputs.
- [Broadened input] → files that decode but contain only silence/no speech now
  start a session that produces little; acceptable and unchanged from live.
- [Upstream `FileDropOverlay` becomes unused] → it is kept in place
  (`handy_core/src/components/**` is an upstream-priority area); deleting it
  would re-conflict on the next merge. It is simply not mounted by the kiword
  shell.
- [Translation drift] → only `en`/`zh` gain the new keys; `bun run
  check:translations` is already failing on this branch because the upstream
  merge has not been localized across all locales. Not introduced here.

## Migration Plan

Additive. `SessionMode::Import` and the `mode` TEXT column are unchanged; the
Tauri command signature is unchanged, so `src/bindings.ts` needs no regeneration
from this change (the merge regenerated it for upstream's own additions). Rollback
is reverting this branch; no schema or data migration either way.
