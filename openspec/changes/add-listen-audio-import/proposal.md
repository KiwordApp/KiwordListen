# Proposal

## Why

Listen can only turn live capture into a meeting record. Users who already have a
recorded meeting file (produced elsewhere, or a call the app did not capture live)
have no way to get the same offline-meeting experience. Upstream Handy added a
"Transcribe File" feature, but it produces plain text only - no speakers, no
meeting structure - so it does not fit Listen's meeting model.

## What Changes

- Add a new `Import` listen session mode that turns a local audio file into a
  full meeting record (segments, chapters, speaker clusters, storage) through the
  same pipeline a live Meeting uses.
- Decode the file as a single far-side (loopback) track; the near/mic side stays
  silent, so existing per-side voice clustering produces `Speaker N` exactly as a
  live meeting does. Users associate clusters to People by renaming, as today.
- Extend the speaker-identity wiring to run for `Import` (today it is Meeting-only)
  and feed the offline pipeline using the rules the replay harness already proves,
  so attribution is not shed under faster-than-realtime feeding.
- Add a Tauri command and a Listen meeting-UI entry to pick a file, start an
  import, and follow progress (position / percent) through to completion.
- Accept only 16 kHz mono 16-bit PCM WAV, matching the existing headless
  `--transcribe-file` path; reject other formats with a clear message.

Non-goals: no new audio codecs, no cloud/remote transcription, no UIA participant
names (an imported file has no meeting window, so clusters stay `Speaker N`).

## Capabilities

### New Capabilities

- `listen-audio-import`: Import a local audio file and produce a complete Listen
  meeting record that behaves like a live-captured meeting.

### Modified Capabilities

None.

## Impact

- Rust: `handy_core/src-tauri/src/listen/session.rs` (new mode, start/stop wiring,
  identity gating), a new offline import driver (decode + feed), `listen/commands.rs`
  (new command), regenerated `src/bindings.ts`.
- Frontend: `src/listen/features/meeting` (import entry + progress), i18n keys.
- No new dependencies (reuse `hound`), no database schema change (`mode` is TEXT).
