# Proposal: Mix Meeting Audio Tracks into a Single ASR Stream

## Context

Listen's meeting pipeline captures two audio tracks and processes them fully
independendently until the (serial) ASR engine:

- **Mic track** ("me") and **process-loopback track** (remote side, e.g. Teams)
  each run their own VAD → segmenter → caption window → scheduler queue.
- The ASR engine is globally serial (`managers/transcription.rs` engine mutex):
  every transcription (2 caption windows ticking every 1.5 s + 2 segment
  queues) competes in one FIFO queue.

Real-world failure observed in meetings: the remote side (Teams) speaks in
long continuous stretches. Because loopback audio rarely drops below the VAD
silence threshold for 450 ms, segments grow to the 12 s forced cut, and the
caption window keeps re-transcribing a ~12 s window every 1.5 s. All of this
piles into the single engine queue, so the remote track's transcript lags
10+ seconds while the mic track (natural pauses, short segments) stays fast.

Speaker attribution does NOT depend on the split tracks: it is computed
purely from the UIA speaker-event timeline (`listen/speaker.rs`: "no voice or
LLM inference") matched against each segment's `[start_ms, end_ms]` window.
The split tracks only feed segmentation.

## Goals

- Mix mic + loopback into ONE audio stream (timestamp-aligned, level-balanced)
  before VAD/segmentation, so meetings run a single VAD, a single segmenter,
  and a single caption window.
- Global silence (nobody speaking) closes segments via the normal 450 ms
  endpoint instead of the 12 s forced cut — the dominant latency fix.
- Halve the number of engine-queue tasks (1 caption window + 1 segment
  stream) so continuous remote speech no longer starves the queue.
- Keep UIA-based speaker attribution, storage, live events, and the frontend
  event contracts unchanged.

## Non-Goals

- No voice-print diarization: overlapping speakers still resolve via the
  Duration Winner rule (UIA); a mixed segment where both sides speak is
  attributed to the longest-overlap speaker (accepted trade-off).
- No new user-facing settings: mixing is unconditional for multi-track
  sessions (single-track sessions bypass the mixer untouched).
- No changes to the capture adapters (`AudioCaptureEngine` trait stays
  dual-channel); mixing lives in the Listen session layer.
- No changes to dictation-without-pid (mic-only) or lecture
  (loopback-only) paths beyond routing them through a pass-through.
