# Requirements

## Functional Requirements

- [ ] FR1 — Track mixing: Meeting mode and Dictation-with-pid mode combine
      the mic track and the process-loopback track into a single mono 16 kHz
      audio stream before VAD/segmentation. Exactly one `ExternalAudioFrame`
      stream reaches the pipeline (one segmenter, one caption window).
- [ ] FR2 — Timestamp alignment: every capture adapter maps its device-local
      sample counter onto one session-relative monotonic timeline before
      mixing. `AudioChunk.capture_start_ms` is therefore session-relative,
      not a per-device counter that restarts at zero. At startup, each track
      is calibrated against the session clock; the mixer applies bounded,
      gradual drift correction while preserving sample order. A chunk is
      emitted only once every contributing track has covered that time span;
      if a track has not delivered data in time (WASAPI loopback emits
      nothing during silence), the mixer pads silence for that track rather
      than stalling. The stall decision is evaluated on timeline coverage
      (whether the track has buffered samples covering the cursor), not
      wall-clock arrival alone, and only declares silence after a grace
      window (100–200 ms) so bursty delivery cannot clip a word onset.
      Audio that arrives after the output cursor has already passed its
      span is dropped (with a logged counter), never mixed retroactively.
- [ ] FR3 — Level balancing: each track is normalized by a sliding RMS (or
      peak) estimate before summing, so one loud side cannot mask the other.
      The per-track gain is capped (≤ ~10 dB boost) and does not adapt while
      a track's RMS sits below a noise-floor threshold (AGC hold), so a
      silent/noisy track is never amplified into a permanent VAD speech
      state (which would defeat the 450 ms endpoint). The summed signal is
      clamped to `[-1.0, 1.0]`.
- [ ] FR4 — Single-track pass-through: sessions with only one active track
      (Lecture = loopback-only, Dictation without pid = mic-only, degraded
      dual-track sessions) bypass mixing with no extra buffering and keep
      their existing behavior.
- [ ] FR5 — Unchanged attribution & storage: speaker attribution continues
      via the UIA `SpeakerTimeline` against segment `[start_ms, end_ms]`;
      segments persist as today (single interleaved sequence). The `MergeState`
      same-track guard is trivially satisfied by the single mixed track.
- [ ] FR6 — Single caption window: the caption worker maintains ONE rolling
      window fed by the mixed stream; `StreamCaptionEvent` semantics
      (line_id/start_ms/speaker/text/is_final) are unchanged.
- [ ] FR7 — New `TrackId` variant (e.g. `Mixed`) identifies frames/segments
      of the mixed stream; bindings are regenerated
      (`bun run bindings:generate`).
- [ ] FR8 — Pause/resume timeline continuity: a capture restart creates a
      new capture epoch, but adapters rebase its device-local counter onto
      the existing session timeline. The mixer resets its jitter buffers and
      re-anchors at the resumed session timestamp; it MUST NOT mix new audio
      at timestamp zero or move output timestamps backwards.

## User Scenarios

1. **Continuous remote monologue** (the reported bug): the Teams participant
   talks for several minutes without pause. Captions for the remote voice
   update at a steady cadence (~1.5 s window tick + one transcription pass,
   not a fixed wall-clock promise); final segments close at natural pauses
   or the 12 s forced cut without queue starvation. Previously this lagged
   10 s+.
2. **Turn-taking**: both sides speak alternately. Every utterance appears as
   one segment attributed via UIA; no interleaving artifacts from two
   independent segmenters.
3. **Overlap**: both sides speak simultaneously. The text contains the mix;
   the segment is attributed to the longest-overlap UIA speaker and flagged
   overlapping (existing rule). Overlapped voices may degrade ASR text
   quality (garbled or hallucinated words are accepted); attribution and
   pipeline stability must hold regardless.
4. **Mic loss mid-meeting**: mic capture dies → mixer degrades to
   loopback-only pass-through with a warning log (existing degradation
   behavior preserved).
