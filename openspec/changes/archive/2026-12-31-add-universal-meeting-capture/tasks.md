# Tasks

Implementation happens in a git worktree per the user's workflow. Layout check showed `handy_core/` is a subdirectory of the single root repo (no nested git repo), so one worktree contains both backend and frontend; all code edits happen under `.worktrees/universal-meeting-capture/`. OpenSpec artifacts stay tracked in the main checkout. All `cargo` commands run inside `<worktree>/handy_core/`; frontend checks (`bunx tsc --noEmit`, `bun run lint`) run at the worktree root.

## 1. Worktree setup

- [x] 1.1 Create root-repo worktree `.worktrees/universal-meeting-capture` on branch `feat/universal-meeting-capture` and verify it appears in `git worktree list`
- [x] 1.2 Verify single-repo layout: `handy_core/` resolves inside the root repo (no nested git repo) so the worktree already contains the backend; `git -C handy_core status` reports the same branch as the root repo

## 2. Backend: device-loopback start path (win_loopback.rs)

- [x] 2.1 Expose a public device-loopback start path in `win_loopback.rs` that reuses `device_capture_activate` + `run_capture_loop` with the same meters/retarget semantics as the process path, and verify `cargo check` passes in `handy_core/`
- [x] 2.2 Add/extend unit tests covering the new start path (successful device binding; reuse of the in-session fallback shape) and verify the targeted `cargo test` module passes

## 3. Backend: session branch + command validation (session.rs, commands.rs)

- [x] 3.1 In `session.rs`, branch Meeting sessions on `process_id`: `Some(pid)` keeps the process-tree path; `None` starts the device-loopback track (still mic-paired when available); targeted-activation failure at startup degrades to the system mix instead of failing the session; verify `cargo check` plus the targeted `cargo test` module passes in `handy_core/`
- [x] 3.2 In `commands.rs`, drop the PID requirement for Meeting mode while keeping Lecture's explicit rejection; add/extend a test asserting both behaviors and verify the targeted `cargo test` passes

## 4. Frontend: Meeting gate + disclosure (MeetingModule.tsx, i18n)

- [x] 4.1 In `MeetingModule.tsx`, make app selection optional for Meeting (keep the Lecture hard gate) and add an i18next disclosure shown when starting without a selection (zh + en strings); verify `bunx tsc --noEmit` and `bun run lint` pass

## 5. Integration verification

- [x] 5.1 Run the full pre-commit check set across both repos (`cargo check` + targeted `cargo test` in `handy_core/`, `bunx tsc --noEmit` + `bun run lint` for the frontend) and verify all pass with no new diagnostics

## Workflow follow-up

- Merge both working branches back to their default branches after review.
- Archive the change once the project's review requirements are satisfied.
