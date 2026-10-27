# Requirements

## Functional Requirements

### FR-1: Active Meeting Persistence

- [ ] After a Meeting session has successfully started capture, the backend
  SHALL create one `meetings` row with `mode = 'meeting'`, its start time, and
  `ended_at = NULL`.
- [ ] The active meeting row SHALL be created before the backend emits the
  `recording` state event, so MCP can distinguish an empty active meeting from
  no active meeting as soon as the Meeting screen reports Recording.
- [ ] The active meeting database ID SHALL remain owned by the active backend
  session for its lifetime.
- [ ] Failed startup SHALL not leave an active meeting row.
- [ ] Cancelling a Meeting SHALL remove its active meeting row and every
  segment written for that row.
- [ ] Stopping a Meeting SHALL retain its existing row and set `ended_at` only
  after the backend has finished accepting and persisting final segments.

### FR-2: Incremental Final Segment Persistence

- [ ] Every finalized Meeting segment accepted by the session collector SHALL
  be persisted to the active meeting during Recording or Paused state.
- [ ] Incremental persistence SHALL preserve the existing capture timestamp,
  attributed speaker, joint speaker label, chapter title, overlap flag, and
  final processed text.
- [ ] Paused periods SHALL not create transcript segments because capture is
  stopped by the existing session lifecycle.
- [ ] A segment persistence failure SHALL be logged and surfaced through a
  retryable session-finalization error; it SHALL not be silently discarded or
  reported as successfully available to MCP.
- [ ] When a final segment cannot be persisted, the active meeting row SHALL
  remain unfinished and SHALL not be reported as a completed meeting until the
  pending segment has been saved or the user explicitly cancels the session.
- [ ] Normal stop SHALL flush accepted pre-stop audio and persist its final
  segments before the meeting is finalized.

### FR-3: Read-Only MCP Meeting Tools

- [ ] `get_live_transcript` SHALL return finalized segments from the active
  Meeting when one exists, constrained by its `minutes` parameter and the
  existing segment cap.
- [ ] The `get_live_transcript` result SHALL include a boolean
  `meetingInProgress` field so an MCP client can distinguish active and
  historical results.
- [ ] When no Meeting is active, `get_live_transcript` SHALL return recent
  finalized Meeting transcript segments without claiming they are live.
- [ ] `get_active_participants` SHALL return `meetingInProgress: true` and
  participants attributed to the active Meeting's persisted segments.
- [ ] When an active Meeting has no attributed segments yet,
  `get_active_participants` SHALL return `meetingInProgress: true` with an
  empty participants list.
- [ ] Both tools SHALL open `listen.db` read-only, keep the configured SQLite
  busy timeout, and return an explicit tool error for a missing or incompatible
  database.
- [ ] The MCP server SHALL expose exactly these two read-only tools.

### FR-4: Claude Desktop Connection Experience

- [ ] The MCP settings module SHALL explain that Claude Desktop starts the MCP
  server after it reloads its configuration; Kiword SHALL not start the server.
- [ ] One-click connect SHALL verify that the sibling MCP executable exists
  before writing Claude Desktop configuration.
- [ ] A successful configuration write SHALL report the config location and
  tell the user to restart or reload Claude Desktop.
- [ ] A configuration or executable error SHALL show localized recovery
  guidance without overwriting unrelated Claude Desktop MCP entries.

## User Scenarios

1. A user starts a Meeting, speaks for several minutes, then asks Claude
   Desktop for the recent transcript. Claude calls `get_live_transcript` and
   receives finalized, attributed segments already written to `listen.db`.
2. A Meeting is recording before anyone speaks. Claude calls
   `get_active_participants` and receives `meetingInProgress: true` with an
   empty list instead of being told no meeting exists.
3. The user pauses a Meeting. Claude can still read segments finalized before
   the pause, and no paused-period segment appears.
4. The user cancels a Meeting. Its active row and any incrementally saved
   segments disappear, so Claude cannot retrieve discarded content.
5. The MCP executable is absent from an incomplete install. One-click connect
   fails before changing Claude Desktop configuration and explains the remedy.

## Acceptance Criteria

- [ ] A real Meeting can be queried from Claude Desktop before Stop is pressed.
- [ ] `get_active_participants` correctly distinguishes no active Meeting from
  an active Meeting with no recognized participants.
- [ ] Stop preserves all finalized pre-stop transcript segments, while Cancel
  removes all content belonging to that active Meeting.
- [ ] The MCP server remains a separate read-only crate with no
  `transcribe-cpp`, `ort`, `cpal`, Tauri, or `handy_core` dependency.
- [ ] Targeted Rust tests, MCP stdio tool tests, `bunx tsc --noEmit`, and
  `bun run lint` pass.
