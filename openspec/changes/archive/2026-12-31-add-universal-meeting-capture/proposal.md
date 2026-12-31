# Proposal

## Why

Meeting auto-detection covers Teams / Google Meet / Zoom desktop, so only those apps can start a Meeting session today: the command layer rejects a Meeting start without a target process, and web meetings (browser-hosted Meet, Zoom web, WebEx, unknown platforms) plus any future conferencing tool are simply unsupported. Users need a universal meeting dictation that works regardless of which app — or browser tab — carries the call, while adapted apps keep the cleanest possible capture.

## What Changes

- Meeting sessions accept an **optional** target application: with a detected app the far-end track captures that app's **process tree** (unchanged behavior, best quality); with no detected app the session starts in a **generic mode** that captures the **system render mix** (device loopback), so web meetings and undetected apps work out of the box.
- Start-time degradation: if process capture fails to activate for a selected app, the session falls back to the system render mix instead of failing to start. Mid-session endpoint following and the existing device-loopback fallback stay as-is.
- Lecture mode is unchanged and still requires a selected application.
- Frontend: the meeting module allows starting without an app selection (Meeting only), with UI copy (i18next) explaining that the system audio mix is recorded when no app is picked.
- Capture mode is pinned at session start; later detection results never swap tracks mid-session. Title keeps its existing fallback chain (detected window title, else timestamp).

## Capabilities

### New Capabilities

- `listen-meeting-capture`: Far-end audio capture semantics for Meeting sessions — tiered target selection (process-tree loopback vs. system render mix), start-time degradation rules, mic best-effort pairing, and the generic (no detection) session contract.

### Modified Capabilities

<!-- None: title fallback chain already exists and is unchanged. -->

## Impact

- `handy_core/src-tauri/src/listen/commands.rs` — FR-2 validation: Meeting no longer requires a PID (Lecture still does).
- `handy_core/src-tauri/src/listen/session.rs` — pid-less Meeting opens a device-loopback track; process-capture activation failure degrades to device loopback at start.
- `handy_core/src-tauri/src/adapters/win_loopback.rs` — promote the internal device-loopback capture path (currently only reachable as the Communications-category fallback) into a public engine start method.
- `src/listen/features/meeting/MeetingModule.tsx` — start gating relaxed for Meeting (selection optional), generic-mode hint copy via i18next.
- No command signature changes (`process_id` is already `Option<u32>`), so `bindings.ts` needs no regeneration.
