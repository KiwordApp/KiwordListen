# Implementation Tasks

- [x] 1. Backend: model availability guarantee
  - [x] 1.1 Add `ensure_model_loaded()` to `TranscriptionManager`
    (managers/transcription.rs), reusing `is_loading` / `loading_condvar` /
    `reload_model_on_next_use` (design D1).
  - [x] 1.2 Add `load_selected_or_fallback_model()` +
    `find_fallback_model(engine_type)` with the two-pass EngineType-aware
    scan (design D2); no write-back to `selected_model`.
  - [x] 1.3 Unit tests: fast path, wait path, failed-load path,
    reload-pending path (FR-1); fallback same-engine, fallback cross-engine,
    no-downloaded-model error (FR-2). Run `cargo test --lib
    managers::transcription`.
- [x] 2. Backend: session start integration
  - [x] 2.1 In `listen/session.rs` `start_with()`: run the guarantee via
    `spawn_blocking` before capture start; return the error on failure
    (design D3).
  - [x] 2.2 Unit test: start with no available model fails cleanly — no
    active meeting row, engine stopped.
- [x] 3. Backend: segment failure event
  - [x] 3.1 Add `ListenTranscriptFailed` specta event next to
    `ListenTranscriptEvent`; register in `lib.rs` `collect_events!`.
  - [x] 3.2 Emit it in `spawn_collector` for `PipelineEvent::Failed`,
    keeping the existing `log::warn!`.
  - [x] 3.3 Run `bun run bindings:generate`; confirm the event appears in
    `handy_core/src/bindings.ts`.
- [x] 4. Frontend: failure visibility
  - [x] 4.1 Subscribe to `ListenTranscriptFailed` in MeetingModule; render
    the latest failure in an inline error strip (Kiword components +
    `kw-*` tokens only).
  - [x] 4.2 Clear the strip on next `ListenTranscriptEvent` and on session
    start.
  - [x] 4.3 Add i18n keys (`transcriptErrorTitle`, `transcriptErrorHint`)
    to `handy_core/src/i18n/locales/en/translation.json` and `zh`.
- [x] 5. Documentation
  - [x] 5.1 Append the 0xc0000139 root-cause correction entry to
    `docs/debug/debug_log.md` (comctl32 v6 manifest; DirectML 0-byte was a
    misdirected lead, with the disproof).
  - [x] 5.2 Append the live-transcription fix closure summary (build.rs
    manifest embedding, `--export-bindings`, verification results, follow-up
    = this change).
- [x] 6. Build-time DLL guards
  - [x] 6.1 In `build.rs`: assert staged DLL size >= 1 MB in
    `stage_onnxruntime_dll()` and `stage_vc_runtime_dlls()`; panic with
    source + staged paths (FR-6).
  - [x] 6.2 Verify with `cargo check` (build.rs runs on any rebuild).
- [ ] 7. Verification
  - [x] 7.1 `cargo test --lib listen::session` and
    `cargo test --lib managers::transcription` all green.
  - [x] 7.2 `bunx tsc --noEmit` and `bun run lint` green.
  - [ ] 7.3 Manual matrix: start while model loading; start with no
    downloaded model; mid-session failure shows error strip; corrupted-DLL
    build panics with named path.
