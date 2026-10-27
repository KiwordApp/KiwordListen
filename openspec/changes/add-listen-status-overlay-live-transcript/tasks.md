# Implementation Tasks

- [x] 1. Backend: expanded-form window sizing
  - [x] 1.1 In `listen/status_overlay.rs`: add `EXPANDED_WIDTH`/`EXPANDED_HEIGHT`
    constants, an `AtomicBool EXPANDED`, and `fn dimensions(expanded: bool)`;
    make `reposition_bottom_center` read the current-form dimensions (design D1).
  - [x] 1.2 Add `#[tauri::command] #[specta::specta] set_listen_status_overlay_expanded()`:
    store flag → `set_size(LogicalSize)` → `reposition_bottom_center` (design D2, FR-2/FR-8).
  - [x] 1.3 In `set_session_state`, reset `EXPANDED`, window size, and position
    to the Pill form before hiding on `Idle`/`Done` (design D1, FR-6).
  - [x] 1.4 Register the command in `lib.rs` command list + `generate_handler`.
  - [x] 1.5 Run `bun run bindings:generate`; confirm `setListenStatusOverlayExpanded`
    appears in `handy_core/src/bindings.ts`.
- [x] 2. Frontend: transcript panel
  - [x] 2.1 In `status-overlay/main.tsx`: hand-written
    `ListenTranscriptEventMirror` type + comment (design D5); subscribe to
    `listen-transcript-event`, buffer last 50, reset on `meeting_id` change
    and on `Idle`/`Done` (design D4, FR-3/FR-5/FR-6).
  - [x] 2.2 Add `expanded` state; pill onClick toggles it and calls
    `commands.setListenStatusOverlayExpanded(next)`; `Idle`/`Done` resets to
    collapsed without calling the command because Rust owns terminal window
    reset (design D3, FR-2/FR-6).
  - [x] 2.3 Render `.transcript-panel` list (speaker prefix + text, empty-state
    placeholder) above the pill; keep visibility fully backend-driven (design D7,
    FR-1/FR-7).
  - [x] 2.4 Pinned auto-scroll: near-bottom check on new segment, `onScroll`
    tracks pinned state (design D6, FR-4).
- [x] 3. Styling + i18n
  - [x] 3.1 In `status-overlay/index.html`: add `.transcript-panel` styles using
    `kw-*` tokens only; sync geometry comment with Rust constants (design D7, FR-9).
  - [x] 3.2 Add i18n keys `expandTranscript`/`collapseTranscript`/`transcriptEmpty`
    under `listen.statusOverlay` in `en` and `zh` translation.json; wire
    `aria-label` on the pill button (design §4, FR-9).
- [x] 4. Verification
  - [x] 4.1 Add and run a focused Rust test for expanded → `Idle`/`Done` →
    new `Recording`; assert the Rust flag and requested dimensions are reset to
    the 240x48 Pill form.
  - [x] 4.2 `cargo check` green (status_overlay + lib.rs changes).
  - [x] 4.3 `bunx tsc --noEmit` and `bun run lint` green.
  - [ ] 4.4 Manual matrix: Meeting/Lecture/Dictation session → expand → segments
    append with auto-scroll → swipe up pauses, scroll to bottom resumes; pause/
    stop/restart covers FR-6/FR-7; pill click never steals focus (FR-2), no
    taskbar entry.
    <!-- NOTE: requires a human-run build with real audio input and OS-level
    checks (focus stealing, taskbar) — not automatable here. All automatable
    verification (Rust focus test ×3, cargo check, tsc, lint) is green. -->
