# Proposal: Complete Listen Meeting MCP Integration

## Context

Kiword Listen already ships a standalone, read-only MCP server and a
one-click Claude Desktop configuration flow. The server currently queries
`listen.db`, but Meeting sessions create their database row and write all
segments only during `stop`. As a result, the two advertised MCP tools cannot
serve their intended live-meeting use case:

- `get_live_transcript` cannot read accepted transcript segments until after
  the meeting ends.
- `get_active_participants` cannot find an active meeting because no row with
  `ended_at IS NULL` exists during recording.

This change completes the Meeting-to-Claude Desktop path while preserving the
established architecture: Claude Desktop launches the independent MCP process,
and that process reads `listen.db` only.

## Goals

- Make finalized Meeting transcript segments available to MCP during recording
  and while paused.
- Represent an active Meeting in `listen.db` from successful session start
  until normal completion or cancellation.
- Return participants associated with the active Meeting through the existing
  read-only MCP tool.
- Make Claude Desktop connection status and recovery guidance clear in Listen
  settings.
- Preserve SQLite WAL concurrency and the MCP server's isolation from
  `handy_core`, audio capture, Tauri, and write access.

## Non-Goals

- Do not add MCP write tools, Google integration, OAuth, IPC, or network
  transport.
- Do not expose partial ASR output; only finalized segments are eligible for
  MCP reads.
- Do not add Claude-generated summaries, real-time subtitles, Lecture, or
  Dictation UX.
- Do not change Meeting capture sources, pause/resume semantics, or speaker
  attribution rules.
