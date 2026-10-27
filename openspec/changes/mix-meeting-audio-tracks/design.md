# Technical Design

## Architecture

Current flow (per-track isolation until the serial ASR engine):

```
mic_rx ──────► pump_track(Mic) ──► caption.win[1] + pipeline segmenter (Mic)
loopback_rx ─► pump_track(Loop) ─► caption.win[0] + pipeline segmenter (Loop)
                                        │
                                        ▼
                          ONE serial ASR engine (FIFO, no priority)
```

New flow (mix once, then a single stream):

```
mic_rx ─────┐
            ├─► TrackMixer ─► pump_track(Mixed) ─► caption.win[0] + segmenter
loopback_rx ┘   (align, level-balance, resample to 16 kHz mono)
```

## Components

### 1. `TrackMixer` (new: `handy_core/src-tauri/src/listen/mixer.rs`)

- Spawned by `spawn_frame_pumps` (listen/session.rs) in place of the two
  per-track pumps when BOTH tracks are active. Consumes
  `(mpsc::Receiver<AudioChunk>, mpsc::Receiver<AudioChunk>)`, emits
  `AudioChunk` (16 kHz mono) on one channel feeding a single `pump_track`.
- Per-track input pipeline: to-mono → `FrameResampler` to
  `WHISPER_SAMPLE_RATE` (reuse `audio_toolkit::resampler`) → sliding RMS
  normalization → jitter buffer.
- Session clock: `AudioChunk.capture_start_ms` MUST be session-relative.
  Capture adapters keep their device-local sample counter private and map it
  onto a session monotonic clock at emission. Each track records a
  `clock_origin_ms` when its first live frame arrives; the mixer uses that
  startup calibration to align the tracks, then applies only bounded gradual
  correction for long-running device clock drift. It never uses arrival time
  as an audio timestamp and never rewrites sample order.
- Jitter buffer keyed on session-relative `capture_start_ms`: output advances
  on the unified timeline when all live tracks have covered the span. A track whose
  buffered samples do not cover the cursor contributes digital silence
  instead of blocking (WASAPI loopback emits no packets during silence);
  the silence declaration is evaluated on timeline coverage (not wall-clock
  arrival alone) with a 100–200 ms grace window, so bursty delivery cannot
  clip a word onset. Per-track buffered depth is capped (~400 ms, Meetily's
  proven bound); a track falling further behind is re-anchored (samples
  below the cursor are dropped). Audio arriving after the cursor has passed
  its span is dropped with a logged counter, never mixed retroactively.
  Output chunk size targets ~100 ms to keep the pipeline fed evenly.
- Sum: `clamp((a * gain_a + b * gain_b), -1.0, 1.0)` with per-track RMS
  gains updated slowly (attack/release ~1 s) to avoid pumping. Gains are
  capped (≤ ~10 dB boost) and held while a track's RMS sits below a
  noise-floor threshold (AGC hold): amplifying a silent mic track's noise
  floor would keep the mixed VAD in permanent speech and defeat the 450 ms
  endpoint (Meetily solved this with a full denoise chain on the mic track
  only; the cap + hold reaches the same VAD stability without new DSP
  dependencies).
- Single live track (other side dropped/failed) → degenerates to a
  pass-through of that track (FR4).
- Pause/resume: stopping capture ends the current capture epoch and drains
  the mixer task. On resume, adapters rebase their newly reset device-local
  counters to the current session-relative timestamp, then the new mixer
  starts with empty jitter buffers and anchors its cursor on the first
  resumed frame. Caption windows reset as today. This preserves the real
  pause gap while ensuring timestamps never move backwards or re-enter at
  zero.

### 2. `TrackId::Mixed` (`audio_toolkit/audio/external_session.rs`)

- Add a `Mixed` variant to the `TrackId` enum (it is `specta::Type`; run
  `bun run bindings:generate` afterwards).
- The mixer stamps every frame `TrackId::Mixed`; the segmenter, scheduler,
  collector, and caption finalize all carry it unchanged.

### 3. Caption worker single-window (`listen/caption.rs`)

- `CaptionWorker.windows: [Arc<TrackWindow>; 2]` keyed by track collapses to
  a single window: only mixed-stream sessions feed captions now, and
  single-track sessions keep one window as today (index by "the one track").
- `finalize_segment(track, …)` ignores the track argument (or takes none).

### 4. Session wiring (`listen/session.rs`)

- `spawn_frame_pumps`: if `loopback_rx` and `mic_rx` are both live → spawn
  mixer + one `pump_track(TrackId::Mixed, …)`. Otherwise keep exactly one
  per-track pump (pass-through, FR4).
- `MergeState.accepts`: the `segment.track_id == self.track_id` check stays
  valid as-is (all mixed segments share `Mixed`).
- Pause/resume: mixer task exits/restarts with the pumps (existing pump
  lifecycle). A resumed capture epoch is rebased onto the existing session
  clock before it reaches the mixer, and `CaptionWorker::reset()` clears the
  single window.

## Data Model

- No DB schema change. `listen.db` rows already interleave tracks sorted by
  `start_ms`; the session `source` column is per-session, not per-track.
- Frontend event payloads (`StreamCaptionEvent`, `ListenTranscriptEvent`)
  keep their shape; `track_id` in bindings gains the `Mixed` variant but no
  frontend consumer branches on it.

## API Changes

- Rust: new `pub(crate) struct TrackMixer` in `listen/mixer.rs`;
  `TrackId` gains `Mixed`; `CaptionWorker` constructor/finalize signature
  simplifies.
- Bindings: regenerate via `bun run bindings:generate` (mandatory per
  project rules, `TrackId` is `#[specta::specta]`-derived).

## Risks & Mitigations

| Risk | Mitigation |
| --- | --- |
| Independent device clocks start at different offsets or drift over long meetings | Adapters map device-local counters to one session clock; startup calibration establishes per-track origins and bounded gradual correction controls drift without reordering samples. |
| Pause/resume resets device-local counters to zero | Each restart is a new capture epoch rebased onto the existing session clock; the restarted mixer uses empty buffers and re-anchors at the resumed timestamp. |
| One side's device fails mid-session | Mixer detects closed/timeout track and pass-through the survivor (FR4). |
| Level pumping / noise-floor amplification from aggressive normalization | Slow RMS gain (≈1 s time constant), gain cap (≤ ~10 dB), AGC hold below a noise floor, and clamp; no compression. |
| Overlap attribution ambiguity | Accepted: Duration Winner + `is_overlapping` flag (unchanged rule, documented in proposal Non-Goals). |
| Overlapped voices degrade ASR text quality (garbled/hallucinated words) | Accepted (same trade-off Meetily lives with): the mix is transcribed as one signal; `is_overlapping` flags the segment and UIA attribution stays stable even when words garble. |
| Global silence never occurs (noisy mic + continuous remote speech) → residual 12 s forced cut | Gain cap + AGC hold prevents the mixer itself from manufacturing speech; halved queue load still bounds lag; residual documented in scenario 1 acceptance (cadence-based, not fixed 2 s). |

## Verification

- Unit tests (`cargo test` in `handy_core/`, listen module only):
  alignment with unequal startup offsets and uneven chunk sizes; bounded
  drift correction; silence padding when one track stalls; gain balancing;
  44.1k→16k input resampling; pass-through with one track; and a
  pause/resume epoch that never emits a timestamp below the prior output.
- `bun run bindings:generate` then `bunx tsc --noEmit` for the frontend.
- Manual meeting test: continuous remote speech ⇒ caption lag < ~2 s,
  segment close on global pauses.
