# Proposal

## Why

A finished Listen meeting keeps only its text. The audio is dropped the moment
capture stops (the PCM lives only in a 90 s in-memory attribution ring), so a
user can read what was said but never hear it again, and the speaker-attributed,
time-stamped transcript cannot be played back against its own recording. A
transcript with per-line timestamps and speakers is only half of the recording;
the missing half is the audio it describes.

## What Changes

- Persist every listen session's audio: mirror the final mixed 16 kHz mono
  stream to disk as one compressed file per meeting.
- Store the recording's location and metadata next to the meeting, remove the
  file when the meeting is deleted, and let the user delete a recording on its
  own (keeping the meeting and transcript) to reclaim disk.
- Add settings for recordings: a master switch that turns saving on or off, and
  a retention window that prunes old recordings automatically.
- Play a meeting's recording in the detail view through a Listen-standard player.
- Keep transcript and audio in sync: clicking a line seeks the player to that
  line's start and plays; the line currently being played is highlighted and
  scrolled into view.
- Let a user mark lines as highlights for later review.
- Imported meetings keep their audio too, so replay works for them as well.

Non-goals: keeping the two raw capture tracks separately (only the mixed track
is stored), waveform editing, transcript editing, and a per-meeting mute
control (the master switch covers it).

## Capabilities

### New Capabilities

- `listen-audio-recording`: Persist each listen session's mixed audio to a
  compressed local file, associate it with the meeting, expose it to the UI,
  honor the save switch and retention window, and delete the file with the
  meeting or on its own.
- `listen-audio-replay`: Play a meeting's saved audio and keep the transcript in
  sync - click-to-seek from a line, follow-highlight of the line being played,
  and user-marked line highlights.

### Modified Capabilities

None. Existing specs (`listen-speaker-attribution`, `listen-speaker-identity`)
are untouched: this change reads their output (segments, speakers) and adds a
new surface, it does not change how speakers are attributed or named.

## Impact

- Rust: `handy_core/src-tauri/src/listen/session.rs` and `listen/mixer.rs` (tap
  the mixed output into a recorder), a new recorder/encoder module and a new
  `listen_audio` table with its accessors in `listen/storage.rs`,
  `listen/commands.rs` (audio path + delete commands), settings (save switch,
  retention) and a retention sweep. One new dependency: a pure-Rust FLAC encoder.
- Frontend: `src/listen/features/history` (player bar, line highlight, mark
  action), a new player component under `src/listen/ui/components`, i18n keys,
  and a regenerated `handy_core/src/bindings.ts`.
