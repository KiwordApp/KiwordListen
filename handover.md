# Handover: Listen real-time caption latency & fragmentation

Status as of 2026-10-15. Written for the next engineer/agent picking this up.

---

## 1. Product context

`kiword Listen` is a meeting / lecture / dictation app built on top of **Handy**.

- `handy_core/` — upstream Handy (own git repo). Frontend `handy_core/src/`, backend `handy_core/src-tauri/`.
  Upstream code should not be modified unless necessary; business code lives in `src/listen/`.
- `src/listen/ui/` — Listen business UI (`kw-*` design tokens, `KiwordButton` / `KiwordCard` / `Modal`).
- All `bun` / `cargo` commands run inside `handy_core/`.

ASR engines:

| engine | crate | streaming |
| --- | --- | --- |
| `transcribe-cpp` 0.2.3 (GGUF / ggml, GPU) | `transcribe-cpp` | **yes** (per family) |
| `transcribe-rs` 0.3.8 (ONNX) | `transcribe-rs` | no |

Actually used model: `nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf`, `arch='parakeet'`,
`supports_streaming=true`, bound to `Vulkan0 (Intel Arc Graphics)`.

---

## 2. The symptom (user report, verbatim intent)

1. **"现在开始，要 2 分钟才出第一句"** — after pressing record, the first caption takes ~2 minutes.
2. **"比较慢的，严重跟不上说话人的语音。而且每一句的内容是切开的，不完整的。"** —
   captions lag speech badly and each sentence is chopped into meaningless fragments, e.g.:

   ```
   16:08:21  如果这个就是。
   16:08:30  Unknown Speaker: 我们把。
   16:08:35  Unknown Speaker: 一下目前不准。
   16:10:16  Unknown Speaker: I.
   ```

Earlier reported symptoms that have already been fixed (do not re-investigate):

- Streaming model silently fell back to the batch pipeline (`model_supports_streaming()` was
  probed before the model was loaded). Fixed in `listen/session.rs` (`start_with` probes after the
  model gate).
- Engine reload storm during batch transcription (`batch_in_flight` + `BatchLease` guard).

---

## 3. Architecture of the live path (current implementation)

```
WASAPI loopback ─┐
                 ├─ TrackMixer (align, AGC, silence pad) ─→ 16 kHz mono, 100 ms chunks
WASAPI mic ──────┘
                          │
             listen/session.rs :: feed_stream
                          │
             StreamRouter::feed   (std::sync::mpsc, UNBOUNDED → never blocks)
                          │
        managers/transcription.rs :: run_stream_worker
                          │  stream.feed(&pcm) per 100 ms frame
                          ▼
              parakeet cache-aware streaming (transcribe-cpp)
                          │  StreamUpdate { committed_changed, tentative_changed, ... }
                          ▼
        StreamCaptionEvent (UI, line_id in-place rewrite)  +  StreamCommittedLine (Rust)
                          │
              listen/session.rs :: spawn_stream_bridge
                          │  (holds each line one step behind to derive end_ms)
                          ▼
        pipeline_tx → collector → SQLite + `listen-transcript-event`
```

Key files and anchors:

### `handy_core/src-tauri/src/managers/transcription.rs`

| lines | what |
| --- | --- |
| 28–31 | `use transcribe_cpp::{...}` — **does NOT yet import** `ExtSlot`, `StreamExtension`, `ParakeetStreamOptions` |
| 45 | `STREAM_PERF_LOG_INTERVAL = 5s` |
| 251–335 | `StreamRouter` — `open()` is an **unbounded** `std::mpsc` channel; `feed()` never blocks |
| 705–712 | `is_model_loaded()` — true if engine present **or** leased **or** batch in flight |
| 1080–1082 | `Successfully loaded transcription model: {} (took {}ms)` ← the load-time log we need |
| 1090–1117 | `initiate_model_load()` — background thread |
| 1124–1132 | `ensure_model_loaded()` → `ensure_model_loaded_with` (L75–116) |
| 1251–1276 | `start_stream_inner()` — atomic single-worker guard, opens router, spawns worker |
| 1278–1297 | `run_stream_worker` — **blocks on the `is_loading` condvar before doing anything** |
| 1315–1333 | takes the engine out of the mutex (`active_engine_lease`) |
| 1338–1357 | caps probe → `Live preview: model ... supports_streaming=...` (INFO) |
| **1427–1437** | **`session.stream(&run_options, &StreamOptions::default())`** ← the only place to tune streaming geometry |
| 1446–1448 | `next_line_id`, `last_committed_ms`, `last_committed_text` |
| 1453–1460 | initial empty tentative `StreamCaptionEvent` |
| 1463–1583 | feed loop |
| **1478** | emit gate: `if update.committed_changed \|\| update.tentative_changed` |
| **1489–1538** | **finalises a line on EVERY commit** (root cause of fragmentation) |
| 1546–1575 | tentative in-place rewrite of the open line |
| 1585–1687 | `Finalize` handling |
| 1606–1646 | residual-tail flush using `stream.text().full` |
| 1883–1889 | `emit_stream_text()` → `StreamTextEvent` (overlay) |
| 2271–2383 | `StreamPerf` (5 s DEBUG line) |

### `handy_core/src-tauri/src/listen/session.rs`

| lines | what |
| --- | --- |
| 48 | `TRACK_CHANNEL_CAPACITY = 512` |
| 357 | `tm.initiate_model_load()` at record start |
| 393 | `ensure_model: ModelGate` |
| **468–477** | **blocking model gate runs BEFORE any capture starts** (`spawn_blocking`) |
| 481 | `streaming_candidate.filter(\|tm\| tm.model_supports_streaming())` |
| 579–587 | `start_stream_with_lines(started_at)` → bridge |
| 641–654 | pump selection (streaming → `spawn_stream_pumps`) |
| 1574–1592 | `spawn_stream_pumps` / `feed_stream` |
| 1599–1620 | `spawn_stream_bridge` (one-line lag for `end_ms`) |

### `src/listen/features/meeting/MeetingModule.tsx`

| lines | what |
| --- | --- |
| 302–318 | merge `listen-transcript-event` fragments by `start_ms + speaker` |
| 371–402 | `events.streamCaptionEvent` rewrites by `line_id`; `is_final && text == ""` → splice |
| 604–610 | `history` cutoff so persisted lines and live captions do not duplicate |
| 624 | `isTentative = "is_final" in curr ? !curr.is_final : false` |

The frontend already supports in-place growth of a live line. The backend simply never feeds it
growing text — it only emits tiny `is_final: true` fragments.

---

## 4. Library facts that constrain the fix (`transcribe-cpp` 0.2.3)

### Streaming options API

```rust
// transcribe-cpp/src/streaming.rs
pub struct StreamOptions {
    pub commit_policy: CommitPolicy,        // Auto by default
    pub stable_prefix_agreement_n: u32,     // 0 = library default
    pub family: Option<StreamExtension>,    // family-specific knobs
}

// transcribe-cpp/src/family.rs
pub struct ParakeetStreamOptions { pub att_context_right: Option<i32> }
pub enum StreamExtension {
    ParakeetStream(ParakeetStreamOptions),          // cache-aware
    ParakeetBuffered(ParakeetBufferedStreamOptions),
    MoonshineStreaming(..), VoxtralRealtime(..),
}

// transcribe-cpp/src/model.rs
pub fn accepts_ext(&self, slot: ExtSlot, kind: u32) -> bool
// types.rs: enum ExtSlot { Run, Stream }
// sys: TRANSCRIBE_EXT_KIND_PARAKEET_STREAM: u32 = 1414744912 (0x54534B50)
```

### Parakeet streaming geometry (the core latency knob)

`transcribe-cpp-sys/include/transcribe/parakeet.h`:

- Cache-aware (`nemotron-speech-streaming-*`) accepts `PARAKEET_STREAM`, **rejects** buffered.
- Buffered (`parakeet-unified-*`) accepts `PARAKEET_BUFFERED_STREAM`, **rejects** stream.
- `att_context_right` menu: `{13, 6, 1, 0}` → lookahead `{1040, 480, 80, 0}` ms (80 ms encoder frame).
- `-1` (default) resolves to the **first menu entry = 13 = 1040 ms**, i.e. max accuracy / max latency.
- Anything else → `INVALID_ARG`.

`transcribe-cpp-sys/src/arch/parakeet/model.cpp` (`stream_begin`, ~L2790–3108):

```
chunk_size_subsequent = subsampling_factor * (1 + chosen_right)   // 8 * (1 + 13) = 112 mel = 1120 ms
chunk_size_first      = sampling_frames_first + subsampling_factor * chosen_right
mel_fed_subsequent    = chunk_size_subsequent + pre_encode_cache_size
stream_feed: no-op until enough mel frames accumulated; right_edge_margin = ceil((n_fft/2)/hop)
```

⇒ With the **default 13**, the model only runs one decode step per **~1.12 s** of audio and looks
**1.04 s into the future**. That alone makes captions coarse and late. With `att_context_right = 1`
it becomes 80 ms lookahead / 160 ms decode step.

### Commit semantics (important, non-obvious)

- `stream_stable_prefix_impl_for_arch`: `"parakeet" → FamilyNativeCommit`.
- Parakeet sets `n_committed_tokens = tokens.size()` whenever tokens change, i.e. **every decoded
  token is immediately "committed"**; `StreamRawTentative` is effectively empty for parakeet.
- `update.audio_committed_ms` is **mel-frame consumption / audio progress**, NOT a text commit
  boundary.
- Consequence: the UI gets a stream of tiny `is_final: true` fragments and almost never a tentative
  tail. `stable_prefix_agreement_n` has no effect on parakeet.

---

## 5. Evidence collected from the last session

Log: `C:\Users\sunia\AppData\Local\app.kiword.listen\logs\handy.log`
(171 721 bytes / 789 lines, last write 2026-10-15 18:16:45 **SGT**; log timestamps are **UTC**,
so the session ran 17:36–18:16 local time).

**Caveat: the log is rotated/truncated by size.** The first surviving line is `09:50:26` and already
shows `823.60s streamed audio`, so the session-start INFO lines
(`Successfully loaded transcription model ... took Xms`,
`Live preview: model ... supports_streaming=...`,
`Live streaming transcription started ...`) are **gone**. The stream start can only be *inferred*
as ≈ `09:36:43` UTC.

### What the numbers say

```
09:50:27  823.60s streamed, 168.45s compute (4.89x real-time),
          committed_audio=823.13s, buffered=470ms, revision=129, 8236 frames, 128 updates emitted
09:51:08  864.50s streamed, 180.72s compute (4.78x), buffered=1050ms, revision=129, 128 emitted   ← 46 s freeze
09:51:13  869.50s, revision=131
09:53:02  946.40s, revision=150      (+12.3 s of audio in 5 s wall clock)
09:53:07  972.90s, revision=150      (+26.5 s in 5 s → ~5x real time)
09:53:12  997.90s, revision=153      (+25.0 s in 5 s)
```

Findings:

1. **Model compute is not the bottleneck.** 3.6–4.9x real-time, `buffered` ≤ ~1.1 s.
2. **`revision` (commit) is very sparse**: 129 revisions over 823 s ≈ one commit per 6.4 s;
   other stretches run 3–10 s per commit, and it froze for 46 s at `823→864 s`.
   Emit condition is `committed_changed || tentative_changed`, so a frozen revision = **no UI update
   at all for 46 s**.
3. **Audio is fed to the stream in bursts up to ~5x real time**, which means something upstream
   accumulated a backlog and then flushed it. The router channel is unbounded, so this is invisible
   to the backpressure path. The cause of the stall is still unknown (see hypotheses).
4. **First caption ≈ 61 s after the (inferred) stream start**, consistent with the user's
   "2 minutes" complaint (the fold-in is approximate; the head of the log is missing).
5. Whole-session persistence produced essentially garbage/very few rows, consistent with
   fragmentation + (likely) language mismatch (see H5).

### What is verified as *not* the problem

- `listen/mixer.rs`: timeline alignment, gap re-anchoring, silence padding, resampling and AGC all
  have unit tests (`uneven_chunks_align_on_one_timeline`, `stalled_track_is_silence_padded`,
  `large_gap_reanchors_and_keeps_the_timeline`, …). No artificial latency there.
- `StreamRouter::feed` is unbounded and non-blocking; audio frames are not dropped by the router.
- Frontend caption handling already supports in-place rewrite of a single growing line.

---

## 6. Competitor reference: Meetily (open source)

Local checkout used for this analysis: `c:\Documents\Myproject\opensource\Handy\Meetily`.
All statements below were read from that source tree; file/line anchors are given so they can be
re-verified.

### 6.1 What Meetily actually does

**Meetily does NOT use native streaming ASR — even for Parakeet.** It runs a VAD-segmented batch
pipeline: Silero VAD cuts utterances, each utterance is transcribed in one shot, and the result is
emitted as a complete segment.

| aspect | Meetily | Listen (current) |
| --- | --- | --- |
| transport | VAD segments → batch `transcribe_audio(Vec<f32>)` | native cache-aware streaming (`Stream`) |
| model | `parakeet-tdt-0.6b-v3-int8` (ONNX, offline TDT) | `nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf` (GGUF, cache-aware streaming) |
| segment/line unit | one VAD utterance | one model commit (a few tokens) |
| partial results | none — `is_partial: false`, *"Parakeet doesn't provide partial results"* | yes (`StreamTextEvent`, tentative rewrite) |
| end-of-line rule | VAD closes on 500 ms silence | every `committed_changed` |
| concurrency | `NUM_WORKERS = 1` — serial, *"ensures transcripts emit in chronological order"* | 1 stream worker, in-order by construction |
| persistence | final segments only, saved incrementally | committed lines, saved incrementally |

Anchors:

| file (under `Meetily/frontend/src-tauri/src/`) | lines | fact |
| --- | --- | --- |
| `audio/pipeline.rs` | 26 | `VAD_REDEMPTION_TIME_MS = 500` (live path); batch paths (`import.rs`, `retranscription.rs`) use `2000` |
| `audio/pipeline.rs` | 15–25 | comment admits: with continuous audio, a long redemption "keeps one VAD segment open indefinitely, **withholds live transcript emission**", tracked as issue **#756** |
| `audio/vad.rs` | 40–61 | `positive_speech_threshold = 0.50`, `negative = 0.35`, `pre_speech_pad = 300 ms`, `post_speech_pad = 400 ms`, `min_speech_time = 250 ms` |
| `audio/vad.rs` | 43–61 | comments record the same bug class we are chasing: an earlier `0.55/0.40` + `400 ms` setup "was **fragmenting speech into 40 ms segments**"; `min_speech_time` was raised `100 ms → 250 ms` to kill tiny fragments |
| `audio/vad.rs` | 70 | VAD runs on 30 ms chunks (480 samples @ 16 kHz) |
| `audio/transcription/worker.rs` | 74 | `const NUM_WORKERS: usize = 1; // Serial processing ensures transcripts emit in chronological order` |
| `audio/transcription/parakeet_provider.rs` | 36–41 | `engine.transcribe_audio(audio)` per segment; `is_partial: false` |
| `config.rs` | 12 | `DEFAULT_PARAKEET_MODEL = "parakeet-tdt-0.6b-v3-int8"` |
| `parakeet_engine/parakeet_engine.rs` | 122, 131 | ONNX checkpoints `parakeet-tdt-0.6b-v3-int8`, `parakeet-tdt-0.6b-v2-int8` |
| `../src/contexts/TranscriptContext.tsx` | 294, 312 | frontend consumes `transcript-update` with `is_partial` (always `false` for Parakeet) |

### 6.2 Why Meetily "keeps up" and we do not

1. **Utterance-shaped output.** A VAD segment *is* an utterance, so every emitted row is complete and
   readable. There is no need to merge fragments because fragments never reach the UI.
2. **No lookahead tax.** Batch decoding of a closed segment uses full (offline) attention — no
   1.04 s lookahead and no ~1.12 s decode step like our parakeet cache-aware default.
   Their latency floor is `500 ms redemption + 400 ms post pad + compute ≈ 1 s` per utterance.
3. **Final-only UI.** Nothing is rendered until it is stable, so the user never sees half-words being
   rewritten.
4. **Serial, chronological emission.** Ordered by construction; no reordering/splice logic needed.

### 6.3 Where Meetily is objectively worse (do not copy)

- **Continuous speech has unbounded latency.** With no 500 ms pause, the VAD segment never closes and
  *nothing* is emitted — an open issue in their own codebase (#756). Our streaming path does emit
  during continuous speech; keep that advantage.
- **No partial feedback.** The user gets zero visual confirmation for the first ~1 s of every utterance.
- **VAD mis-timing directly damages the transcript** — the comments in `vad.rs:43–61` document a
  released bug where speech was split into 40 ms segments.
- **`NUM_WORKERS = 1`** leaves throughput on the table for long audio; we already emit in order from
  a single stream worker, so this is an implementation detail rather than a design advantage.

### 6.4 What to borrow

- **Borrow the output shaping, not the transport.** Meetily validates that users judge quality by the
  *shape* of emitted rows (one row = one utterance), not by the transport underneath. That is exactly
  hypothesis **H3**: keep our streaming transport, assemble committed tokens into utterance-shaped
  lines before finalising.
- **Reuse their VAD constants as a sanity reference for our line-boundary heuristics**: ~500 ms of
  silence closes an utterance, ~250 ms is the minimum meaningful speech. Our proposed idle flush of
  ~900 ms is deliberately more conservative than their 500 ms because we also emit live tentative
  text; 500–900 ms is the defensible range.
- **Keep final-only persistence.** Both projects persist only stable lines and never write the same
  audio twice — this confirms the "no second transcription pass" decision in §10.

### 6.5 What this does *not* explain

- Meetily has **no** 2-minute first-caption problem because it starts a fast, small ONNX batch model
  per segment; our delay is dominated by engine/model loading (H1) plus the streaming geometry (H2).
  The competitor comparison therefore supports H2/H3 but says nothing about H1.
- Their checkpoint (`parakeet-tdt-0.6b-v3-int8`, ONNX) is a different family from ours
  (`nemotron-3.5-asr-streaming`, GGUF). Do **not** conclude from their behaviour that our model is
  multilingual or suitable for Mandarin — see **H5**.

---

## 7. Hypotheses (ranked)

**H1 — model load blocks session start (most likely explanation of "2 minutes").**
`listen/session.rs:468–477` runs the blocking `ensure_model` gate **before** capture starts, so the
user presses record and nothing is captured until the GGUF/Vulkan engine finishes loading. On Intel
Arc, engine construction has previously been measured at ~50 s per build (`joint=51569.5ms`), so two
builds ≈ 2 min. Needs confirmation from the `took {}ms` line at `transcription.rs:1082` on a fresh
run (it is currently rotated away).
*If true*, the fix is to keep the model warm (preload at app start / on model selection, disable
idle unload while a Listen session is expected) and surface load progress in the UI, rather than to
touch the stream.

**H2 — default `att_context_right = 13` gives a 1.04 s lookahead and a ~1.12 s decode step.**
Explains coarse, laggy captions in steady state. Low-risk fix: request
`ParakeetStream(ParakeetStreamOptions { att_context_right: Some(1) })` when the model accepts
`TRANSCRIBE_EXT_KIND_PARAKEET_STREAM`.

**H3 — per-commit finalisation chops the transcript.**
`transcription.rs:1489–1538` turns every commit into one `is_final: true` line. With parakeet
committing a few tokens at a time (and H2 making it even finer), the result is the user-visible
"我们把。" / "一下目前不准。" fragmentation. Fix: buffer committed text into one open line and only
finalise on a sentence boundary / utterance gap / length cap, while continuing to rewrite the open
line as tentative so the live caption still grows in real time.

**H4 — unexplained feed stalls produce bursts up to 5x real time.**
Observed but not explained. Candidates: the 46 s `revision` freeze is real silence in the meeting
(most likely for a Teams call), or the worker thread is descheduled (Vulkan/Intel Arc driver, log
rotation I/O, UIA observer thread at 1 Hz). Worth instrumenting rather than guessing.

**H5 — language mismatch.**
The user's meetings are mostly Mandarin; a `nemotron … streaming en` checkpoint would explain the
garbled fragments (`I.`) and the "content is cut apart / incomplete" feel. Verify the model id and
whether a multilingual streaming checkpoint is available before chasing decode tuning further.

---

## 8. Recommended next steps

### 8.1 Confirm H1 (do this first, it is the "2 minutes")

Run one short session and read the log immediately (before rotation):

```powershell
# start recording, speak for ~10 s, stop, then:
Select-String -Path "$env:LOCALAPPDATA\app.kiword.listen\logs\handy.log" `
  -Pattern "Successfully loaded transcription model|Live streaming transcription started|Live preview: model"
```

`took {}ms` answers whether the 2 minutes is model loading.
If it is, the real fix is outside the streaming worker (preload / keep warm / show progress), because
`session.rs` starts capture only after the gate.

### 8.2 Kill H2 (low risk, high value)

In `managers/transcription.rs`, replace

```rust
let mut stream = match session.stream(&run_options, &StreamOptions::default()) {
```

with a probed family extension:

```rust
let mut stream_options = StreamOptions::default();
if session.model().accepts_ext(
    ExtSlot::Stream,
    transcribe_cpp::sys::TRANSCRIBE_EXT_KIND_PARAKEET_STREAM,
) {
    stream_options.family = Some(StreamExtension::ParakeetStream(
        ParakeetStreamOptions { att_context_right: Some(1) }, // 1040 ms -> 80 ms lookahead
    ));
}
let mut stream = match session.stream(&run_options, &stream_options) { .. }
```

Imports to add at L28–31: `ExtSlot`, `ParakeetStreamOptions`, `StreamExtension`.
`accepts_ext` must be called **before** `session.stream(...)` (the `Stream` borrows `session`).

### 8.3 Fix H3 (fragmentation)

Rework the emit block at `transcription.rs:1478–1576`:

- keep `pending_text` / `pending_start_ms` / `last_growth_ms`;
- append each newly committed delta to `pending_text`;
- keep rewriting the open `line_id` with `is_final: false` and the **whole** `pending_text`
  (+ `text.tentative`) so the caption grows smoothly;
- finalise (`is_final: true` + `router.emit_line`) only when
  `ends_utterance(pending_text)` (`. ! ? 。 ！ ？ …` possibly followed by closing quotes),
  or `committed_ms - last_growth_ms >= ~900 ms`,
  or `pending_text` exceeds ~120 chars;
- the `Finalize` branch (`L1606–1646`) must flush `pending_text` + the residual `stream.text().full`
  suffix instead of only the suffix.

### 8.4 Instrument (cheap, decisive)

- Log `time to first commit` right after the first non-empty committed text:
  `first committed text after {} ms of audio ({} ms since stream start)`.
  It lands early in the log, so rotation will not hide it.
- Log how long `run_stream_worker` waited on the `is_loading` condvar
  (`transcription.rs:1292–1297`) and include it in the existing
  `Live streaming transcription started` INFO.
- Optionally emit one DEBUG line from `feed_stream` when the inter-chunk arrival gap exceeds ~1 s,
  to pin down H4.

### 8.5 Verify

```powershell
cd handy_core
cargo check
cargo test --lib managers::transcription
cargo test --lib listen::session        # 31 tests were green before this handover
```

No `#[specta::specta]` command or event type changes are required for 8.2–8.4, so
`bun run bindings:generate` is not needed. Then re-run a 2-minute session and compare:

- wall clock from pressing record to the first caption (target: well under 2 s once the model is
  warm; the model-load component is reported separately);
- number of `StreamCommittedLine`s vs. the old run for the same audio length (should be fewer,
  longer, and end at sentence boundaries);
- in `Live preview perf`, `buffered` should stay < ~500 ms and `revision` should advance every
  ~160 ms during speech instead of every 3–10 s.

---

## 9. Open questions for the next expert

1. Is the 2 minutes actually model load? (H1) — needs the `took {}ms` line.
2. Is the model genuinely multilingual? What is the exact model id and `stt.variant`?
   `Live preview: model ... arch='parakeet' variant='...'` logs it at session start.
3. Should the idle-unload watcher be suspended while a Listen session is running, and should the
   model be preloaded on selection?
4. Is `att_context_right = 1` acceptable for the target accuracy, or should it be `6` (480 ms)
   for a middle ground? (Menu is discrete: 13 / 6 / 1 / 0.)
5. Why does `streamed audio` occasionally advance ~5x wall clock (H4)? Does it correlate with the
   UIA observer or with the 46 s `revision` freeze?

---

## 10. Do-not-redo list

- Do **not** re-diagnose "streaming model falls back to batch" — fixed (`listen/session.rs:481`).
- Do **not** re-diagnose the engine reload storm — fixed (`batch_in_flight` + `BatchLease`).
- Do **not** modify `listen/mixer.rs` for latency; alignment/padding is tested and not the cause.
- Do **not** add a second transcription pass; the committed lines are persisted directly
  (`StreamCommittedLine` → `spawn_stream_bridge` → collector).
- Do **not** rely on `stable_prefix_agreement_n` for parakeet; it is ignored by
  `FamilyNativeCommit`.
