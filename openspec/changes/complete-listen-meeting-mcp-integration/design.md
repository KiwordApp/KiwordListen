# Technical Design: Complete Listen Meeting MCP Integration

## Scope

This change completes the existing Meeting-to-MCP data path. The MCP process
continues to be an independent stdio server launched only by Claude Desktop
and reads `listen.db` using SQLite read-only mode. No named pipe, HTTP server,
or direct process communication is introduced.

## Current Gap

`SessionManager` currently buffers finalized segments in memory and calls
`StorageManager::save_meeting` only at normal stop. Consequently,
`get_live_transcript` sees no current content, and
`get_active_participants` cannot find its `meetings.ended_at IS NULL` query
target. The data model already supports an active row because `ended_at` is
nullable.

## Data Flow

```text
successful Meeting start
  -> StorageManager::create_active_meeting(...)
  -> ActiveSession { meeting_id, ... }
  -> emit Recording

finalized collector segment
  -> existing speaker attribution
  -> StorageManager::append_meeting_segment(meeting_id, ...)
  -> listen.db (WAL)
  -> independent MCP server reads the committed segment
  -> Claude Desktop tool response

stop
  -> stop capture and drain pipeline
  -> persist all accepted final segments
  -> StorageManager::complete_meeting(meeting_id, ended_at)

cancel
  -> StorageManager::delete_meeting(meeting_id)
```

## Backend Model

Extend the private `ActiveSession` with the database identifier of its active
Meeting:

```rust
struct ActiveSession {
    meeting_id: i64,
    mode: SessionMode,
    // Existing capture, pipeline, segment, and observer state.
}
```

Only Meeting mode is in scope for live MCP. The storage API must nevertheless
remain mode-neutral enough to preserve current completed-record behavior.

### Storage Operations

Replace the monolithic stop-only persistence path with focused, transactional
operations:

* `create_active_meeting(mode, title, started_at) -> meeting_id`

* `append_meeting_segment(meeting_id, SegmentInput)`

* `complete_meeting(meeting_id, ended_at)`

* existing `delete_meeting(meeting_id)`

`append_meeting_segment` uses the same mapping now performed at stop:
capture-time rebasing, UIA speaker attribution, Unknown Speaker fallback,
joint labels, overlap state, and chapter title. Keep this mapping in one
shared helper so incremental writes and finalization cannot diverge.

The active row is inserted only after capture and pipeline startup have both
succeeded, and before `Recording` is emitted. If row creation fails, startup
rolls capture back and reports an error instead of recording without a
queryable active meeting.

The in-memory segment list may remain only as a retry buffer for a failed
append. It must not become a second normal persistence source. Stop drains the
pipeline first, retries any buffered failed final segments, then completes the
active row. It must not insert a duplicate meeting or duplicate segments.

### Failure Policy

Database writes are a data-loss boundary. A failed `append_meeting_segment`
must not be silently logged and forgotten. The session retains the failed
final segment in a retry buffer, keeps the row active, and exposes a retryable
finalization error when Stop cannot produce a complete saved record. The row
must not be marked complete while accepted segments remain unpersisted, and
MCP therefore cannot claim the failed segment was available. Cancel remains
the explicit action that discards both the active row and retry buffer.

## MCP Tool Semantics

`get_live_transcript(minutes?)`:

* Applies the existing `[1, ...]` minute lower bound and segment cap.

* Queries the active Meeting first when a row has `mode = 'meeting'` and
  `ended_at IS NULL`.

* Returns JSON containing `meetingInProgress`, `minutes`, and ordered finalized
  segments. `meetingInProgress` is `true` only for an active Meeting row.

* With no active Meeting, queries recent completed Meeting segments and returns
  `meetingInProgress: false`.

`get_active_participants()`:

* Finds the active Meeting only (`mode = 'meeting'`, `ended_at IS NULL`).

* Returns `meetingInProgress: true` even before a segment exists.

* Lists distinct attributed speaker names from persisted segments; the existing
  Unknown Speaker handling remains intact.

Neither tool writes data, loads application code, or assumes the main app is
running. A nonexistent database, missing schema, or SQLite failure becomes a
tool error with a clear recovery message.

## Claude Desktop Connection

`connect_listen_claude_desktop` retains its JSON merge and idempotence
behavior, with two additions:

1. Verify the sibling `kiword-mcp-server.exe` exists before modifying
   `claude_desktop_config.json`.
2. Return connection metadata sufficient for the UI to show the config path
   and reload instruction.

The generated configuration continues to pass the absolute `listen.db` path
through `--db`, including portable installs. Unrelated `mcpServers` entries
are always preserved.

## UI

Keep the existing MCP settings card and add only the missing operator feedback:

* concise description of what Claude can read during a Meeting;

* successful configuration location and “restart/reload Claude Desktop” step;

* localized executable/configuration error guidance;

* pending button state using `aria-busy` and an `aria-live` result line.

All text uses `listen.mcp.*`, Kiword components, `kw-*` tokens, and `cn()`
where conditional classes are required.

## Files Expected To Change

* `handy_core/src-tauri/src/listen/session.rs`

* `handy_core/src-tauri/src/listen/storage.rs`

* `server/src/main.rs`

* `handy_core/src-tauri/src/listen/claude_connect.rs`

* `src/listen/features/mcp-settings/McpSettingsModule.tsx`

* `handy_core/src/bindings.ts` only if the connection command return type
  changes, generated through the existing bindings workflow

* English and Chinese translation resources, plus required locale entries

## Validation

* Focused Rust tests for active row creation, incremental segment persistence,
  stop completion, cancellation cleanup, and write-failure behavior.

* Server tests against a temporary SQLite database for active and completed
  transcript queries, empty active participants, missing database, and
  read-only behavior.

* `cargo check` in `handy_core/src-tauri/` and `server/`.

* `bun run bindings:generate` only if specta command payloads change.

* `bunx tsc --noEmit` and `bun run lint` in `handy_core/`.

* Manual Claude Desktop flow: connect, reload Claude Desktop, start Meeting,
  query both tools mid-session, pause/resume, stop, and cancel a separate
  Meeting.

