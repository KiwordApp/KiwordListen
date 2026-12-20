# Design

## Context

See proposal.md - Why. The relevant current state (all under
`handy_core/src-tauri/src/listen/`):

- The only place a session's audio becomes a single stream is `session.rs`:
  `spawn_frame_pumps` runs `mix_tracks` for a mixed session (Meeting, Lecture
  with a picked app, and Import), which emits 16 kHz mono `AudioChunk`s stamped
  with a session-relative `capture_start_ms`; a single-track session instead
  pumps its one live track straight to the pipeline. `spawn_stream_pumps` uses
  the same `mix_tracks`, so one attachment point covers every session kind.
- `AudioChunk.capture_start_ms` is the session clock every downstream stage
  agrees on. `speaker/side_tap` and the ASR pipeline already share it.
- Segments are persisted rebased onto the wall clock:
  `segments.start_ms = started_at + capture_ms` (`session.rs` `to_segment_input`
  and the live events). So a line's offset into the recording is
  `segments.start_ms - meetings.started_at`.
- `listen.db` is built from one `BASELINE_SCHEMA_SQL` with `CREATE TABLE IF NOT
  EXISTS`, no `user_version`, and no migration script (comment at `storage.rs`
  line 35). New objects are added as new `IF NOT EXISTS` statements; existing
  tables are never altered in place.
- No encoder is available: the tree carries `hound` (WAV write) and decoders
  only (`symphonia`, `rodio`, `symphonia-adapter-libopus`).
- `tauri.conf.json` has `assetProtocol.enable = true` with scope `**`, and
  `HistorySettings.tsx` already plays a saved WAV via `convertFileSrc(path,
  "asset")` — but the upstream `AudioPlayer` exposes no external `seek`, and it
  is upstream UI, which Listen rules say not to reuse for new Listen surfaces.
- Listen settings are read through `get_settings(app)` (e.g.
  `speaker_attribution_mode`), a specta type regenerated into `bindings.ts`.

## Goals / Non-Goals

**Goals:**

- One compressed audio file per session, on the same timeline as the segments.
- A Listen-standard player whose position drives transcript highlighting, and
  whose position any transcript line can set.
- Recording control (master switch) and housekeeping (retention) without a
  background service.

**Non-Goals:**

- Separate near/far raw tracks (only the mixed stream is kept).
- Waveform rendering, trimming, or audio editing.
- Changing speaker attribution/naming, or the upstream dictation history (which
  already keeps its own WAVs and is a different feature).

## Decisions

### Decision: Mirror the mixed stream at the pipeline inlet

Attach the recorder in `spawn_frame_pumps`: for a mixed session, tap the
`mix_tracks` output before `pump_track`; for a single-track session, tap the
one live `pump_track`. Both forward the exact chunks the pipeline receives, so
the recording is byte-for-byte the audio that was transcribed and its timeline
needs no extra mapping.

*Alternatives:* add a sink inside `TrackMixer` - rejected, a single-track
session never runs the mixer and `TrackMixer` is a pure synchronous struct.
Tap the per-side `MixerTapFrame`s - rejected, those are pre-AGC per-side, not
the mixed stream the user wants.

### Decision: A dedicated encoder thread behind a bounded channel

A session-scoped worker thread owns the file and the encoder; the pump sends
`AudioChunk`s over a bounded `SyncSender` (the `side_tap` pattern). Encoding
16 kHz mono well outpaces realtime, so backpressure is a safety net, not a
throttle. The worker (not the mixer) owns the file, so it survives a pause/
resume epoch switch unchanged.

*Alternative:* encode inline in the async pump - rejected, blocking disk I/O on
the mixer task would stall the live pipeline and the realtime captions.

### Decision: Record FLAC with a pure-Rust encoder

Encode the mixed stream to FLAC (`flacenc`). Lossless, no C toolchain, so the
per-platform builds stay as they are; roughly half of WAV size (~50 MB/h at
16 kHz mono).

*Alternatives:* WAV (`hound`, already present) - rejected, ~115 MB/h and the
user asked for compression. Opus - rejected for this cut: lossy and it adds a
libopus encode dependency, where the tree only has decode today.

### Decision: Store the recording in a new table, not a column on `meetings`

Add a `listen_audio` table (`meeting_id` PK -> `meetings`, `path`, `codec`,
`sample_rate`, `channels`, `duration_ms`, `bytes`, `created_at`) and write the
file to `<app_data_dir>/listen_audio/meeting-<id>.flac`.

*Rationale:* the schema rule is `CREATE TABLE IF NOT EXISTS` with no in-place
`ALTER`; a new table needs no migration, while a new column on an existing
table would. It also leaves room for metadata without touching `meetings`.

*Alternative:* add `audio_path` to `meetings` and rely on a clean-upgrade
(delete the DB) - rejected: the new-table route keeps existing history and
follows the established convention.

### Decision: Gaps are filled with silence to preserve the timeline

The worker places each chunk at `capture_start_ms` (samples = ms * 16) and pads
with digital silence when a chunk starts past the encoder's write position (a
pause gap). The file is therefore positionally aligned with the segment
timeline without any per-line bookkeeping: playback position `p` ms maps to
session ms `p`.

*Alternative:* let a pause collapse the timeline - rejected, it would desync
every later line.

### Decision: A Listen player component, extended for external seek

Add `ListenAudioPlayer` under `src/listen/ui/components`, built on a native
`<audio>` element with `kw-*` tokens, exposing an imperative `seek(seconds)`
and a time-update callback. The detail view owns the player instance; clicking
a line calls `seek((seg.start_ms - meeting.started_at) / 1000)` then play.

*Alternative:* reuse the upstream `AudioPlayer` - rejected: it has no external
seek, and reusing upstream UI for a new Listen surface fights the project's
component and merge rules.

### Decision: Highlights are a new table keyed by segment

Add `segment_highlights` (`segment_id` PK -> `segments` ON DELETE CASCADE,
`created_at`). Marking inserts, unmarking deletes; the detail view reads marks
with the segments and can filter to them. Same no-migration rationale.

*Alternative:* add `is_highlight` to `segments` - rejected (in-place column).

### Decision: Recording deletion is independent of meeting deletion

The store exposes one `delete_audio(meeting_id)` accessor that removes the file
and the `listen_audio` row; `delete_meeting` calls the same cleanup so both paths
converge. A frontend command exposes the standalone deletion. Deleting audio
never touches `meetings`, `segments`, or `segment_highlights`, so a recording can
be dropped while its transcript and highlights stay.

*Alternative:* only delete on meeting deletion - rejected: the user asked to be
able to drop a recording on its own to reclaim disk without losing the record.

### Decision: Recording control and retention as settings, pruned on launch

Add to the Listen settings a `save_recordings` flag (default on) and an
`retention_days` value (default unlimited). A sweep at startup removes
recording files and `listen_audio` rows older than the window; it never touches
`meetings`. No scheduler is added.

## Risks / Trade-offs

- [Disk growth ~50 MB/h] -> compression, the master switch, and retention; a
  recording can be deleted on its own or with its meeting.
- [Encoder stalls the mixer] -> dedicated thread + bounded channel; FLAC at
  this rate is far faster than realtime, and a stall is observable (dropped/
  queued frames counter, as the side tap already reports).
- [Pause/resume timeline drift] -> the worker pads by `capture_start_ms`, so
  resumed audio keeps its session position.
- [Missing/unreadable file] -> the detail view treats "no audio" as normal and
  keeps the transcript usable (a spec scenario).
- [Segment vs audio off-by-a-frame] -> both derive from the mixer's single
  `capture_start_ms` clock, so line starts and file positions share one origin
  (`started_at`).
- [New dependency] -> a pure-Rust encoder keeps cross-platform builds unchanged
  and adds no system library.

## Migration Plan

Additive. The two new tables are created by `IF NOT EXISTS` at open, so an
existing `listen.db` upgrades itself and no data is touched. The recordings
directory is created on first use. Rollback: remove the feature; leftover tables
are inert and leftover audio files are ignored. No version bump or manual
migration in either direction.

## Open Questions

- FLAC block size / compression level tuning (defaults are fine to start).
- Whether to also record single-track dictation sessions (out of scope here;
  the attachment point supports it later without redesign).
