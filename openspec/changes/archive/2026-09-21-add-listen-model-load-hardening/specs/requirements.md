# Requirements

## Functional Requirements

### FR-1: Synchronous Model Availability Guarantee

- [ ] `TranscriptionManager` SHALL expose a synchronous
  `ensure_model_loaded()` that blocks until a selected model is loaded or an
  error is produced, reusing the existing `is_loading` / `loading_condvar`
  pair.
- [ ] `ensure_model_loaded()` SHALL wait for any in-flight background load to
  finish before evaluating model state.
- [ ] When `is_model_loaded()` is true and no reload is pending, it SHALL
  return immediately without a new load attempt.
- [ ] When `reload_model_on_next_use` is set, it SHALL clear the flag and
  perform exactly one reload.
- [ ] It SHALL attempt at most one load; if that attempt fails it SHALL
  return the load error instead of retrying or blocking indefinitely.
- [ ] A unit test SHALL cover: already-loaded (fast path), in-flight load
  (wait path), failed load (error path), and reload-pending (reload path).

### FR-2: Fallback Model Selection

- [ ] When the selected model cannot be loaded (not found or not
  downloaded), the manager SHALL fall back to a downloaded model.
- [ ] Fallback selection SHALL prefer a downloaded model of the same
  `EngineType` as the selected model, then any downloaded model, then fail
  with an explicit "no downloaded model" error.
- [ ] The user's `selected_model` setting SHALL NOT be rewritten by a
  fallback load.
- [ ] A fallback load SHALL be visible through the existing
  `model-state-changed` events (started / completed for the fallback id).
- [ ] A unit test SHALL cover: fallback within same engine type, fallback
  across engine types, and no downloaded model (error path).

### FR-3: Segment Failure Visibility

- [ ] The session collector SHALL emit a new specta-registered
  `ListenTranscriptFailed` event (meeting id, start/end ms, error message)
  when a `PipelineEvent::Failed` arrives, instead of only logging it.
- [ ] `ListenTranscriptFailed` SHALL be registered in `lib.rs` so
  `bindings.ts` exports it.
- [ ] The Meeting UI SHALL subscribe to the event and show the most recent
  failure (message + retryable hint) in an inline error area, using Kiword
  components, `kw-*` tokens, and i18next strings (en + zh).
- [ ] Repeated failures SHALL update the error area rather than stacking
  entries.
- [ ] A clearing of the error area SHALL occur on the next successful
  `ListenTranscriptEvent` and on session start.

### FR-4: Session Start Integration

- [ ] Listen session start SHALL call the availability guarantee before
  capture starts; failure SHALL roll capture back and surface the error to
  the caller (and thus the UI).
- [ ] The blocking guarantee SHALL run off the async runtime (e.g.
  `spawn_blocking`), never blocking a Tauri async worker thread on the
  condvar.
- [ ] The existing `initiate_model_load()` preheat SHALL be kept as the fast
  path; the guarantee is the deterministic bottom layer.
- [ ] A session-level test SHALL verify that start fails cleanly (no active
  meeting row, capture stopped) when no model is available.

### FR-5: Debug Log Corrections

- [ ] `docs/debug/debug_log.md` SHALL gain a root-cause correction entry:
  0xc0000139 was caused by missing Common-Controls v6 manifest on test
  binaries (comctl32 binding to 5.82, `TaskDialogIndirect` unresolved); the
  DirectML 0-byte DLL was a misdirected lead, recorded with why it failed as
  an explanation.
- [ ] `docs/debug/debug_log.md` SHALL gain a closure summary of the
  live-transcription fix (build.rs manifest embedding, `--export-bindings`
  flag, verification results) and the follow-up work this change performs.

### FR-6: Build-Time DLL Integrity Guards

- [ ] `stage_onnxruntime_dll()` and `stage_vc_runtime_dlls()` SHALL panic
  when a staged DLL is missing or smaller than 1 MB, so a corrupted cache
  fails the build instead of shipping a broken binary.
- [ ] The panic message SHALL name the source path and staged path.

## User Scenarios

1. User starts a Meeting minutes after launch while the model is still
   loading in the background: start blocks briefly (waiting on the condvar),
   then proceeds; the first transcript appears as soon as audio is captured.
2. User deletes the models folder (or the selected model was never
   downloaded) and starts a Meeting: the session falls back to another
   downloaded model when one exists; otherwise the start fails with a clear
   "download a model first" message instead of a silent eternal wait.
3. Transcription repeatedly fails mid-session (e.g. engine crash): the user
   sees the failure message in the Meeting UI and can stop/retry, rather
   than watching an empty transcript grow old.
4. A developer machine has a corrupted pyke/ORT cache producing a 0-byte
   DLL: `cargo build` panics with a named path instead of producing a
   binary that fails at startup.
