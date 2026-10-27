# Implementation Tasks

- [x] 1. Persist active Meeting state
  - [x] 1.1 Add storage operations to create an active meeting, append one
    finalized segment, and complete a meeting without duplicating rows.
  - [x] 1.2 Add the active database meeting ID to `ActiveSession` only after
    capture and pipeline startup succeed, then create the row before emitting
    Recording.
  - [x] 1.3 Extract shared segment-to-storage mapping so incremental writes and
    stop completion preserve identical attribution and timestamps.
  - [x] 1.4 Delete the active meeting and all its segments when Cancel
    succeeds; leave no orphaned active row after failed startup.

- [x] 2. Make final transcript segments live-readable
  - [x] 2.1 Persist each collector-accepted finalized Meeting segment during
    Recording and Paused lifecycle states.
  - [x] 2.2 Record and surface segment write failures without silently losing
    accepted content; keep failed final segments in a retry buffer and the
    active row unfinished.
  - [x] 2.3 Drain accepted audio and final segments before setting `ended_at`
    on Stop, retrying buffered writes before completion.
  - [x] 2.4 Add focused session and storage tests for start, incremental write,
    pause, stop, cancel, duplicate prevention, and write failure.

- [x] 3. Correct MCP query semantics
  - [x] 3.1 Make `get_live_transcript` prefer active Meeting segments and
    return explicit `meetingInProgress` state.
  - [x] 3.2 Make `get_active_participants` distinguish an empty active Meeting
    from no active Meeting and filter to Meeting mode.
  - [x] 3.3 Add temporary-database server tests for active, completed, empty,
    missing-schema/database, and read-only paths.
  - [x] 3.4 Confirm the server tool list remains exactly the two existing
    read-only tools and its lockfile excludes heavy application dependencies.

- [x] 4. Complete Claude Desktop connection UX
  - [x] 4.1 Validate the sibling MCP executable before changing Claude Desktop
    configuration.
  - [x] 4.2 Return safe connection metadata without losing idempotent config
    merge behavior or unrelated MCP entries.
  - [x] 4.3 Show localized success, reload guidance, pending status, and
    actionable failure feedback in `McpSettingsModule`.
  - [x] 4.4 Regenerate bindings if the command's typed return value changes;
    add required English, Chinese, and validation-required locale strings.

- [x] 5. Verification
  - [x] 5.1 Run focused Listen storage/session tests and server tests.
  - [x] 5.2 Run `cargo check` in `handy_core/src-tauri/` and `server/`.
  - [x] 5.3 Run `bunx tsc --noEmit` and `bun run lint` in `handy_core/`.
  - [ ] 5.4 Manually connect Claude Desktop and query both MCP tools during a
    real Meeting before Stop, after Pause, after Stop, and after Cancel.
