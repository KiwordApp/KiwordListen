# Technical Design: Listen Meeting Session Controls

## Scope

This change connects existing Listen session infrastructure to the main window. It adds a Windows process picker, typed lifecycle commands, a Meeting feature module, and state synchronization. It does not alter the ASR pipeline, storage schema, speaker resolver, or status-overlay window architecture.

## Architecture

```text
MeetingModule
  -> generated commands.startListenSession({ mode: "meeting", processId })
  -> listen::commands
  -> SessionManager
  -> process loopback + microphone capture
  -> existing ExternalAudioSession / storage / status overlay

listen-session-state-event
  -> MeetingModule state
  -> existing status-overlay webview
```

## Backend

### Process Discovery

Add a Windows-only process discovery module owned by `handy_core/src-tauri/src/listen/`. It returns a specta-compatible `CaptureProcess`:

```rust
pub struct CaptureProcess {
    pub process_id: u32,
    pub executable_name: String,
    pub window_title: String,
}
```

The discovery implementation enumerates visible top-level windows, discards blank titles and Kiword's own PID, resolves executable names, and returns one deterministic entry per PID. The start command validates that the selected PID remains eligible immediately before calling `SessionManager::start`.

### Lifecycle Commands

Extend `listen::commands` with asynchronous commands:

```text
list_listen_capture_processes() -> Vec<CaptureProcess>
start_listen_session(mode, process_id) -> ()
pause_listen_session() -> ()
resume_listen_session() -> ()
stop_listen_session() -> ()
cancel_listen_session() -> ()
get_listen_session_state() -> ListenSessionStateEvent
```

`start_listen_session` accepts the existing `SessionMode` so the API is reusable, but the new UI invokes it only with `meeting`. `process_id` is required for Meeting and Lecture and ignored for Dictation. The command layer owns argument validation and turns internal errors into stable, user-facing error categories where possible.

Register commands in `lib.rs`, include required types/events in tauri-specta collection, then regenerate `bindings.ts`.

### Pause Semantics

The current `SessionManager::pause` is state-only, which would make the UI misleading. Refactor `ActiveSession` to retain the selected process ID and support capture suspension:

1. On pause, transition only after stopping capture and closing the current input streams.
2. Keep the external session and collector alive so already accepted audio can finish processing.
3. On resume, create new capture channels, restart the process and microphone streams using the saved PID, and attach the new frame pumps to the existing external session.
4. If restart fails, preserve an accurate Paused state and report an error. Do not claim Recording until both tracks are live.
5. Stop drains all previously accepted input and persists the session; cancel discards it as today.

The implementation must verify whether `ExternalAudioSession` permits reattaching senders after its input channel has closed. If it does not, introduce the smallest session-owned input-router abstraction that keeps the external session input open across pauses. The frontend contract does not change.

## Frontend

Create `src/listen/features/meeting/MeetingModule.tsx` and render it from `ListenApp` for the `meeting` route.

The module owns:

- process list loading, refresh, selection, and stale-selection clearing;
- backend session state initialization and event subscription;
- pending action state and localized errors;
- a preflight view, active-session controls, finalizing state, and completion route to History.

Use `KiwordCard`, `KiwordButton`, `KiwordDropdownMenu` or the existing project select pattern, and `kw-*` design tokens. Keep controls accessible with semantic labels, disabled explanations, and keyboard operation.

The module must not duplicate session truth in a global store; the backend event and `getListenSessionState` remain authoritative. Local UI state is limited to selected process, fetched process list, pending action, and temporary error presentation.

## State Model

| Backend state | Meeting UI |
| --- | --- |
| `idle` / `done` | Select a process and start |
| `recording` | Display selected source; pause, stop, cancel |
| `paused` | Display selected source; resume, stop, cancel |
| `finalizing` | Display finalizing state; disable lifecycle controls |

`listen-session-state-event` remains the single cross-window notification. The payload is extended only if the Meeting module needs selected process metadata that cannot be reliably retained locally; otherwise no event schema change is needed.

## Error Handling

- Process no longer exists: clear selection, refresh list suggestion.
- Microphone permission or capture failure: show the backend message with a link/action only when an existing platform command supports remediation.
- Another session is active: synchronize from backend state and do not offer a second start.
- Finalization failure: preserve the terminal backend state, log the detailed error, and tell the user whether transcripts could have been saved.

## Files Expected To Change

- `handy_core/src-tauri/src/listen/commands.rs`
- `handy_core/src-tauri/src/listen/session.rs`
- `handy_core/src-tauri/src/listen/` process-discovery module
- `handy_core/src-tauri/src/lib.rs`
- `handy_core/src/bindings.ts` (generated)
- `src/listen/features/meeting/MeetingModule.tsx`
- `src/listen/ui/ListenApp.tsx`
- English and Chinese Listen translation resources, plus project-required locale updates

## Validation

- Rust unit tests for process filtering and valid/invalid lifecycle transitions.
- Rust tests for pause/resume capture behavior using a fake `AudioCaptureEngine`.
- `bun run bindings:generate`
- `bunx tsc --noEmit`
- `bun run lint`
- Windows manual test: start, pause, resume, stop, and confirm a completed meeting appears in History.
