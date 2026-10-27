# Technical Design

## Architecture

All backend changes live in the existing layers; no new modules.

```
TranscriptionManager (managers/transcription.rs)
  + ensure_model_loaded()            # sync bottom layer, reuses condvar
  + load_selected_or_fallback_model()# selection + engine-type-aware fallback
  + find_fallback_model(engine)      # same EngineType first, then any downloaded

listen/session.rs
  start_with()
    + spawn_blocking(ensure_model_loaded)   # before engine.start_*_capture
    + roll back capture on failure
  spawn_collector()
    PipelineEvent::Failed => emit ListenTranscriptFailed  (in addition to log)

listen/ui (MeetingModule.tsx)
  + subscribe ListenTranscriptFailed -> inline error area
```

Dependency direction stays Listen → managers (adapters layer not yet built).

## Key Decisions

### D1: `ensure_model_loaded()` mirrors Kiword L968-1004

Pseudo-structure (final code in Rust, English comments):

```rust
pub fn ensure_model_loaded(&self) -> Result<()> {
    let mut attempted_once = false;
    loop {
        let mut is_loading = self.is_loading.lock().unwrap();
        while *is_loading {
            is_loading = self.loading_condvar.wait(is_loading).unwrap();
        }
        let reload_pending = self.reload_model_on_next_use.load(Ordering::Acquire);
        if self.is_model_loaded() && !reload_pending {
            return Ok(());
        }
        if attempted_once {
            anyhow::bail!("no transcription model available");
        }
        *is_loading = true;
        drop(is_loading);
        if reload_pending {
            self.reload_model_on_next_use.store(false, Ordering::Release);
        }
        let result = self.load_selected_or_fallback_model();
        let mut is_loading = self.is_loading.lock().unwrap();
        *is_loading = false;
        self.loading_condvar.notify_all();
        result?;
        attempted_once = true;
    }
}
```

Rationale for "one attempt, then fail": an unbounded loop can spin forever on
a permanently broken model dir; a clear error beats a hang (the exact bug
this change kills).

### D2: Fallback improves on Kiword

Kiword's `find_any_downloaded_fallback_model` (L952-966) picks any downloaded
model — an ONNX model can be handed to a GGUF-only flow. Handy has
`EngineType` on `ModelInfo`, so the fallback scan is two passes over the
model list:

1. same `engine_type` as selected AND `is_downloaded`
2. any `is_downloaded`

`selected_model` is never written back (unlike Kiword, which persists the
fallback choice). The user's explicit choice survives; a later fixed install
of the selected model wins again naturally.

### D3: Async integration via `spawn_blocking`

`start_with` runs on the Tauri async runtime; `loading_condvar::wait`
blocks the OS thread. Calling `ensure_model_loaded()` directly would stall a
worker thread and, worst case, deadlock runtime polling. Therefore:

```rust
let tm = app.state::<Arc<TranscriptionManager>>().inner().clone();
let load_result = tokio::task::spawn_blocking(move || tm.ensure_model_loaded())
    .await
    .expect("model-load task panicked")?;
```

Placed before `engine.start_process_capture` / `start_mic_capture` so a
failure rolls back nothing (capture not yet started) and no active meeting
row is created. `start_with` already returns `anyhow::Result`, so the error
propagates to the command layer and the UI through existing error paths.

The `initiate_model_load()` preheat call stays where b1 put it: it shortens
the typical wait (model usually loaded by the time start blocks on the
condvar).

### D4: `ListenTranscriptFailed` event

New specta event next to `ListenTranscriptEvent` in `listen/session.rs`:

```rust
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
pub struct ListenTranscriptFailed {
    pub meeting_id: i64,
    pub start_ms: i64,
    pub end_ms: i64,
    pub error: String,
}
```

The collector emits it for every `PipelineEvent::Failed` while keeping the
existing `log::warn!` (log stays the debugging source of truth; the event is
the UI channel). Registration in `lib.rs` + `bun run bindings:generate`.

### D5: UI error area

MeetingModule gains a small error strip under the transcript list: latest
failure message + (when `retryable` semantics are needed later) an i18n
hint. State rule: overwrite on each failure, clear on success event or on
session start. Components: existing Kiword components only, `kw-*` tokens
only; strings via i18next (`transcriptErrorTitle`, `transcriptErrorHint`,
en + zh).

### D6: Build guards extend existing staging

`stage_onnxruntime_dll()` / `stage_vc_runtime_dlls()` already copy DLLs;
after each copy, assert `metadata().len() >= 1_000_000` (VC runtime DLLs are
~100KB-1MB; onnxruntime.dll ~20MB — a 1 MB floor catches 0-byte/failed
copies without false positives). Panic names both source and destination
paths. This goes one step beyond Kiword, whose guards only check existence.

## Test Plan

- Unit (transcription manager): FR-1 four paths, FR-2 three paths — reuse
  the existing in-crate test harness pattern from `listen/session.rs`
  (fake engine + temp storage).
- Unit (session): start fails cleanly when no model available (no active
  meeting row, engine stopped).
- Static: `bunx tsc --noEmit`, `bun run lint` after frontend changes;
  `cargo check` after each backend task; `bun run bindings:generate` after
  event registration.
- Manual: scenarios 1-4 of the requirements; verify `model-state-changed`
  events still fire unchanged.
