# Proposal: Listen Model Load Hardening

## Context

The live-transcription fix (model preheat + `ListenTranscriptEvent` broadcast)
closed the "stuck at Finalizing with no transcript" bug for the happy path, but
the failure paths remain silent. Verified gaps in the upstream
`TranscriptionManager` (handy_core/src-tauri/src/managers/transcription.rs):

1. `initiate_model_load()` (L744-771) is fire-and-forget: a failed preheat only
   writes `error!` log output. No caller can detect it; the first transcription
   segments then all fail downstream.
2. There is no synchronous guarantee between "start using the model" and
   "model is actually loaded". The `is_loading` + `loading_condvar`
   infrastructure exists (L745, L767-769) but nothing waits on it outside the
   background thread itself.
3. `load_model_with_device()` hard-fails with "Model not downloaded"
   (L531-535) when `settings.selected_model` is missing — there is no
   fallback to another downloaded model.
4. `PipelineEvent::Failed` in the session collector
   (listen/session.rs L934-945) is only `log::warn!`-ed. The frontend never
   learns that segments are failing, so the UI keeps waiting on a transcript
   that will never arrive — the exact "stuck at Finalizing" symptom, one level
   deeper.

Reference implementation: Kiword (`C:\Documents\Myproject\Kiword`)
already solved 1-3 in
`src-tauri/src/handy_core/managers/transcription.rs`
(`ensure_model_loaded` L968-1004, `load_selected_or_fallback_model`
L901-949, `find_any_downloaded_fallback_model` L952-966) and proved them in
production. Its fallback has a known weakness this change fixes: Kiword picks
any downloaded model with no engine-type compatibility check.

Note: `model-state-changed` events (loading_started / completed / failed) and
`initiate_model_load` already exist upstream and are NOT in scope.

## Goals

- Guarantee model availability synchronously before transcription is used,
  with at most one load attempt and a clear error on failure.
- Fall back to a downloaded, engine-compatible model when the selected model
  is unavailable; produce an explicit error when nothing is downloadable.
- Surface per-segment transcription failures to the session UI so the user
  sees an error instead of an eternal wait.
- Record the corrected 0xc0000139 root cause and this change's closure in
  `docs/debug/debug_log.md` (the DirectML 0-byte lead was a misdirection).

## Non-Goals

- No ORT / DirectML changes: upstream already removed the Windows
  `ort-directml` feature and links the official baseline ORT dynamically in
  CI (`ORT_LIB_LOCATION` + `ORT_PREFER_DYNAMIC_LINK=1`); local dev only needs
  env vars, no code.
- No changes to `model-state-changed` event semantics.
- No idle-unload behavior changes (audit only).
- No retry queue for failed segments (the `retryable` payload stays logged;
  retry is future work).
