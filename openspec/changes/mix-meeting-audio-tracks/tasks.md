# Implementation Tasks

- [x] 0. Session-clock capture contract
    - [x] 0.1 Make `AudioChunk.capture_start_ms` session-relative in every
          capture adapter; keep device-local sample counters private and
          calibrate each track's first frame against one session monotonic
          clock
    - [x] 0.2 Add a capture epoch on pause/resume: rebase restarted device
          counters onto the current session timestamp and preserve the pause
          gap instead of restarting at zero
    - [x] 0.3 Unit tests: unequal track startup offsets, bounded long-run
          device-clock drift correction, and resume timestamps that remain
          strictly after the last pre-pause output
- [x] 1. TrackMixer core (`listen/mixer.rs`)
    - [x] 1.1 Per-track input path: to-mono → `FrameResampler` to 16 kHz →
          sliding RMS gain tracker
    - [x] 1.2 Jitter buffer keyed on `capture_start_ms` with silence padding
          for stalled tracks and ~100 ms mixed output chunks
    - [x] 1.3 Sum + clamp, single-track pass-through fallback
    - [x] 1.4 Unit tests: uneven chunk alignment, stalled-track padding,
          gain balance, 44.1 kHz input, pass-through, late-arrival drop
          (audio behind the cursor is discarded, not mixed), AGC hold
          (gain does not rise while a track's RMS is below the noise floor),
          re-anchor (buffer depth cap drops samples below the cursor), and
          independently clocked tracks with calibrated startup offsets
- [x] 2. Track plumbing
    - [x] 2.1 Add `TrackId::Mixed` in `audio_toolkit/audio/external_session.rs`
    - [x] 2.2 Wire mixer into `spawn_frame_pumps` (dual-track → mixer + one
          `pump_track(Mixed)`; single-track → existing per-track pump)
    - [x] 2.3 Verify pause/resume/cancel lifecycle exits the mixer task with
          the pumps; resume starts a fresh capture epoch with empty mixer
          buffers and a session-relative re-anchor
- [x] 3. Caption single window (`listen/caption.rs`)
    - [x] 3.1 Collapse `CaptionWorker` to a single window fed by the mixed
          (or single) stream; simplify `finalize_segment`
    - [x] 3.2 Update existing caption unit tests
- [x] 4. Bindings & frontend
    - [x] 4.1 Run `bun run bindings:generate` in `handy_core/`
    - [x] 4.2 `bunx tsc --noEmit`; confirm no frontend consumer branches on
          `track_id`
- [ ] 5. Verification
    - [x] 5.1 `cargo test` for listen + audio_toolkit modules (targeted)
    - [ ] 5.2 Manual: Teams meeting — continuous remote speech captions
          land at a steady cadence (~1.5 s window tick + one transcription
          pass, acceptance is the cadence and no unbounded queue growth,
          not a fixed 2 s wall time — CPU models transcribe slower);
          segments close on natural turn-taking pauses; overlap segments
          may garble text but attribution via UIA stays correct; dictation
          (no pid) and lecture unaffected
