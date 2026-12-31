# Design

## Context

Meeting capture today requires the user to pick a specific application: `start_listen_session` rejects a Meeting request without a PID (`commands.rs`), and the session layer hard-fails loopback startup when `process_id` is `None` (`session.rs`). Process-tree loopback is well established in `win_loopback.rs` (activation via `AUDIOCLIENT_ACTIVATION_PARAMS`, communications-category retargeting, endpoint following, device-failure recovery), but device-level loopback exists only as an in-session fallback path (`fall_back_to_device_loopback`) and is unreachable at session start.

The frontend already passes `process_id: number | null` (`MeetingModule.tsx`), and the Tauri command signature is `Option<u32>` — `bindings.ts` needs no regeneration.

See proposal.md for motivation and specs/listen-meeting-capture/spec.md for requirements.

## Goals / Non-Goals

**Goals:**

- Let Meeting sessions start without a selected app; capture falls back to the system render mix.
- Keep process-tree loopback as the first-class path when an app is selected.
- Degrade gracefully at startup: targeted activation failure falls back to the system mix instead of failing the session.
- Keep Lecture mode strictly PID-gated.
- Pin the capture source for the session lifetime; late provider hits only backfill metadata.

**Non-Goals:**

- No changes to meeting detection, title resolution, or provider logic (current behavior is sufficient for v1).
- No speaker attribution changes (existing voiceprint clustering stays).
- No UIA-based web observation.
- No mid-session source switching.

## Decisions

### D1: Expose a public device-loopback start path in `win_loopback.rs`

The device-level loopback code exists but is only reachable as an in-session fallback. We add a public start path that reuses `device_capture_activate` and mirrors the process-loopback semantics: same capture loop, same endpoint meters, same retarget handling — bound to the default render device instead of a process tree.

*Alternative considered:* synthesizing a fake "system" PID to reuse the process-tree path — rejected because it would silently distort tree semantics and diagnostics.

### D2: Session-layer branch on `process_id: None` for Meeting mode

`session.rs` currently does `process_id.ok_or_else(...)` when `use_loopback`. For Meeting sessions we branch:

- `Some(pid)` → existing process-tree loopback path, unchanged.
- `None` → device loopback track (D1), still paired with the mic track when available.

`resolve_session_title` already handles the pid-less case (timestamp title), so no change is needed there.

### D3: Startup degradation to system mix

If targeted activation fails at startup (activation error, no active audio session), the session logs the cause and starts the capture loop on the device loopback track rather than failing `start_listen_session`. This reuses the same degradation shape as the in-session `fall_back_to_device_loopback`.

*Alternative considered:* failing the session and surfacing an error — rejected: the user asked to record the meeting, and the system mix is acceptable per spec (see "Targeted capture degrades to the system mix at start").

### D4: Command validation relaxed for Meeting only

`commands.rs` drops the PID requirement for Meeting mode. Lecture keeps its hard requirement. No signature change: `process_id` is already `Option<u32>`, so `bindings.ts` is untouched.

### D5: Frontend gate becomes a soft disclosure

`MeetingModule.tsx` replaces the `requiresProcess && !selected` hard gate with:

- Meeting: selected app becomes optional; when none is selected, show an i18next disclosure that the system mix will be recorded (spec scenario "Generic mode discloses system-mix recording").
- Lecture: keep the existing hard requirement.

All new strings go through i18next (zh + en).

### D6: Capture source pinned at session start

Provider hits that arrive after start only backfill metadata (title/payload); they never switch the audio track. This is already the behavior for titles; we document it as an invariant and keep the code path unchanged.

## Risks / Trade-offs

- [System mix records unrelated audio (notifications, other apps)] → Disclosed in the UI before start (spec); process-tree remains the default whenever an app is selected.
- [Device loopback path is less battle-tested than the process path] → Reuses the same capture loop and meters as the in-session fallback; covered by a startup-degradation test.
- [Mic pairing quality in generic mode] → Best-effort, same as targeted mode; no new mixing logic.
- [Relaxed validation could let Lecture regress] → Lecture branch keeps its explicit rejection with a test.

## Migration Plan

Single change set, no data migration. Rollback = revert the commit; no schema or bindings changes to unwind.

## Open Questions

None — deferred items (mid-session switching, UIA observation) are explicitly out of scope per the proposal.
