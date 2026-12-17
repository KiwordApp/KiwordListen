# Design

## Context

See proposal.md - Why. The relevant current state (all under
`handy_core/src-tauri/src/listen/`):

- A session is driven by `ExternalAudioSession`, a source-agnostic pipeline
  (downmix, resample to 16 kHz mono, VAD, endpointing, parallel ASR) that accepts
  arbitrary `ExternalAudioFrame`s.
- `session.rs::start_with` decides the tracks per `SessionMode`, then wires the
  pipeline, the side-tap, the identity engine, the collector, and storage. Today
  `mix = use_loopback && use_mic`, so a single-track session never mixes.
- Speaker attribution is dual-track by wiring, not by algorithm: `build_identity`
  returns `None` unless `mode == Meeting`; `spawn_side_tap` only spawns a worker
  when `mix`; `line_request` reads per-side shares from the `SideTap`. The engine
  itself (`IdentityCore` / `WindowClusterer`) runs per side and clusters a
  single populated side correctly.
- `mixer.rs` maps `Mic` to the near side and `Loopback` to the far side; on a
  single populated track the other side is silent.
- Speaker naming (`storage/naming.rs`) only auto-names far-side clusters from UIA
  microphone evidence; without evidence clusters stay `Speaker N`, and manual
  rename binds a cluster to a person.
- `replay.rs` already proves the offline path: it feeds WAV samples into the same
  side-tap and identity engine faster than realtime using a rendezvous tap channel
  and a long per-line wait, and clusters speakers without running live capture.
- The headless `--transcribe-file` path (`lib.rs`) accepts only 16 kHz mono 16-bit
  PCM WAV via `hound`, and is text-only.

## Goals / Non-Goals

**Goals:**
- Turn a local WAV into a meeting record that is indistinguishable, downstream,
  from a live-captured Meeting (segments, chapters, speaker clusters, storage,
  history, skills).
- Reuse the existing pipeline and identity engine; add wiring, not a second
  transcription path.
- Keep attribution working when the file is processed faster than realtime.

**Non-Goals:**
- New audio codecs (MP3/M4A/FLAC) or resampling of arbitrary input rates.
- Cloud/remote transcription.
- UIA participant names or roster for imported files (there is no meeting window).
- Live monitoring/playback of the imported audio.

## Decisions

### Decision: Add a new `SessionMode::Import`
Add `Import` (persisted `mode = "import"`) rather than reuse `Meeting`. Meeting's
start path requires a target process id and spawns a UIA observer; an import has
neither. A dedicated mode keeps the branches explicit and leaves Meeting's live
logic untouched. `mode` is a TEXT column, so no migration.

*Alternative:* reuse `Meeting` with a source flag - rejected: it forces "is this a
process/file" branching through the whole start path.

### Decision: Feed the decoded file as the lone far-side (loopback) track
Route decoded samples through the existing mix path with the near/mic side silent
(`mix = true`, only the loopback input active). The mixer then emits tap frames with
`far` voiced and `near` silent, `dominant_side` picks Far, and the existing far-side
clusterer yields `Speaker N`. This reuses `SideTap`, `line_request`, the identity
engine, and far-side naming with no engine changes.

*Alternatives:* feed as the near side - rejected (near cap is 4 and near clusters do
not take part in the existing naming path); bypass the mixer and drive `SideTap`
directly - rejected (more new code for the same result; the mixer already handles a
single live track).

### Decision: Allow the identity engine for `Import`
`build_identity` currently filters on `mode == Meeting`. Relax the gate to also build
for `Import` so the import session gets the same engine (still gated by the
`speaker_attribution_mode` setting and the bundled-model load/self-check).

### Decision: Decode with the existing WAV reader; reject anything else
Reuse the `hound` 16 kHz mono 16-bit PCM validation from `--transcribe-file`. The
importer reads the file in bounded chunks and streams frames into the pipeline
(never loading the whole file), so a long meeting does not balloon memory. Other
formats are rejected with the same clear message.

*Alternative:* port upstream's symphonia decoder - deferred: it adds a dependency and
resampling for a first cut whose value (meeting structure) is independent of codec.

### Decision: Feed offline with a bounded, attribution-preserving driver
Attribute each committed line synchronously over a rendezvous tap channel and wait
long enough to always collect the engine's intended label, mirroring `replay.rs`,
instead of the live 400 ms `LINE_TIMEOUT` + backfill. The driver feeds frames on a
background task while the pipeline's ASR remains the throughput bottleneck, so the
identity queue does not back up past its shed threshold.

*Alternative:* pace decoding to realtime - rejected: a one-hour file would take an
hour. *Alternative:* reuse the live collector's 400 ms timeout unchanged - rejected:
faster-than-realtime feeding can shed lines the same audio would label live.

### Decision: New command + reuse session-state events for progress
Add a Tauri command to start an import from a file path; report progress and outcome
through the existing listen session state/event surface so the meeting UI's single
source of truth is preserved.

## Risks / Trade-offs

- [Attribution shed under fast feeding] → rendezvous tap channel plus a long per-line
  wait (the replay rule), so the engine is never asked to drop a label it owes.
- [No UIA on import → no auto names] → by design; clusters are `Speaker N` and the
  user renames them, which binds a person exactly as live. Documented in the spec.
- [Far-side soft cap (8)] → a recording with many voices may over-merge beyond the
  cap; acceptable for a first cut and unchanged from live behavior.
- [WAV-only limits usability] → explicit first-cut non-goal; the rejection message
  states the required format so users can convert.
- [Large files] → streamed decode and the existing 90 s side-tap ring bound memory;
  no whole-file buffering.

## Migration Plan

Additive. `mode = "import"` is a new stored value; existing meetings are unaffected.
The identity gate change is additive (only `Import` gains it). Rollback is removing
the mode/command/UI; no schema or data migration either way.
