# Design

## Context

See proposal.md — Why. Current state and constraints that shape the approach:

- Listen is a Tauri 2 app with one Rust process: business code lives under
  `handy_core/src-tauri/src/listen/` (`mod.rs` registers state, `lib.rs`
  registers `#[specta::specta]` commands and `tauri_specta::Event` events;
  frontend types come from the generated `handy_core/src/bindings.ts`).
- Agent-related backend pieces already exist: `claude_bar.rs` and `agent_bar.rs`
  discover existing Claude Code / Codex sessions and send a single command
  (`claude --bg --resume`, `codex queue`); `claude_connect.rs` resolves CLIs on
  PATH (`resolve_cli`) and spawns helpers without a console window; `skills.rs`
  tracks the Codex / Claude Code / WorkBuddy skill targets.
- Persistence is a single local SQLite database `listen.db` owned by
  `StorageManager` (`listen/storage.rs`), whose schema is built from one
  create-if-not-exists baseline string on every open (no versioned migrations).
- Frontend modules live in `src/listen/features/<feature>/`, the shell and
  top-level navigation in `src/listen/ui/ListenApp.tsx` (`ListenModule`,
  `NAV_ITEMS`), shared visual primitives in `src/listen/ui/components/`
  (`KiwordButton`, `KiwordCard`, `KiwordDropdownMenu`, `Modal`), and all copy
  in `handy_core/src/i18n/locales/*/translation.json` under `listen.*`.
- Orca (MIT) solves the same problem in Electron/Node: an `orcad` runtime with
  RPC, four structured transports (`claude-sdk`, `codex-app-server`,
  `acp` shared by 23 agents via `AcpDialect`, `jsonl-rpc`), a PTY fallback, a
  unified session/event model, per-provider native session handles, staged
  in-session agent switching, and a picker + harness-switcher UI. Listen borrows
  the architecture and interaction model, not Orca's Electron/Node process or
  RPC stack.

## Goals / Non-Goals

**Goals:**

- One adapter contract so Claude Code, Codex, and ACP agents share the same
  session host, normalized event model, persistence, and UI.
- Streaming turns, tool activity, permission prompts, cancellation, and
  background turns.
- Durable local conversations in `listen.db` with create/rename/pin/delete,
  resume, and unread/running indicators.
- In-session agent switching with native-session resume where supported.
- Catalog-driven agent support: adding another ACP-compatible agent is data,
  not new UI or host code.

**Non-Goals:**

- PTY/terminal fallback mode, remote hosts, sync, or mobile.
- Porting Orca's RPC layer, Electron renderer, journal database, worktree
  features, or provider-handle fork chains.
- Importing arbitrary existing on-disk agent sessions (the command bar keeps
  that send-only path); resuming a conversation's own native session is in scope.
- Model selection, message queuing, or MCP-based delivery.

## Decisions

- **D1 — Rust-native structured session host inside Listen, not a sidecar.**
  New module `listen/agent/` with `catalog.rs`, `event.rs`, `manager.rs`,
  `store.rs` and `adapters/{mod.rs, claude.rs, codex.rs, acp.rs}`.
  `AgentChatManager` is Tauri-managed `Arc` state holding
  `session_id -> SessionRuntime` (child process, active turn, cancel handle,
  pending permission responder). Commands are `listen_agent_*` Tauri commands;
  streaming updates go through one typed `ListenAgentChatEvent` event.
  Reuses `resolve_cli`, the existing no-console spawn pattern, and SQLite.
  Alternatives: a Node sidecar reusing Orca's runtime (rejected — adds a Node
  runtime and packaging burden and a second IPC bridge); one-shot CLI per
  message with no host (rejected — cannot stream, persist, or answer
  permissions). This replaces the "port Orca's host" idea; we port the shape.

- **D2 — One adapter contract, one normalized event model.**
  Each adapter owns only: launching its protocol child, sending one turn
  (prompt/image-free text), cancelling a turn, answering a permission request,
  and shutting down. It translates its protocol frames into:

  `AgentEvent`: `SessionNativeId` (native resume id assigned), `TurnStarted`,
  `TextDelta`, `MessageCompleted`, `ToolCallStarted` (id, name, input),
  `ToolCallCompleted` (id, output, is_error), `PermissionRequested` (id, title,
  detail, options), `PermissionResolved`, `TurnCompleted` (usage if reported),
  `TurnFailed` (actionable message), `TurnStopped`, `ProcessExited`.

  Every event carries `session_id`, `turn_id`, and a per-session `seq`. Unknown
  protocol frames are ignored rather than fatal so newer CLI versions do not
  break older Listen builds. The adapter trait is:
  `start_turn`, `cancel_turn`, `answer_permission`, `shutdown` (async).
  Alternatives: per-protocol UI models (rejected — duplicates transcript/rendering
  work); passing raw protocol JSON to the frontend (rejected — leaks protocol
  drift into UI and bindings).

- **D3 — Per-protocol adapters model the process lifetime each protocol needs.**
  - **Claude Code** (`claude`): print mode with `--output-format stream-json`
    and `--verbose`; resume the native session with `--resume <native_id>`;
    leverage bidirectional stream-json (`--input-format stream-json`) for
    permission control requests where the installed CLI supports it, otherwise
    launch with a conservative permission mode and say so in the transcript.
    One process per turn is sufficient (state lives in Claude's own session
    store); the `system` init frame yields the native session id, and
    `assistant` / `user` / `stream_event` / `result` frames map to the event
    model. Cancellation terminates the child.
  - **Codex** (`codex app-server`): long-lived JSON-RPC over stdio per session
    (`initialize`, `thread/start`, `thread/resume`, `turn/start`, interrupt);
    the thread id is the native id; server approval requests map to
    `PermissionRequested`. Idle processes are evicted after a timeout and
    transparently resumed on the next turn.
  - **ACP** (Agent Client Protocol): one generic adapter, long-lived child per
    session, NDJSON JSON-RPC over stdio: `initialize`, `session/new`,
    `session/load` (resume when advertised), `session/prompt`, `session/cancel`,
    `session/update` notifications, and `session/request_permission` requests.
    Per-agent launch specs (`command`, `args`, `env`, capability/dialect flags,
    login guidance, minimum version) are adapted from Orca's `ACP_LAUNCH_SPECS`.
    Claude Code and Codex stay on their native transports above and are not ACP
    entries — Orca's `ACP_LAUNCH_SPECS` list excludes both for the same reason.
    First release ships a small verified ACP set (e.g. Gemini CLI
    (`gemini --acp --approval-mode default`), OpenCode (`opencode acp`), Qwen
    Code (`qwen --acp`)); a new ACP agent is one catalog entry plus
    verification.
  Alternatives: Claude Agent SDK (rejected — Node-only); implementing only ACP
  (rejected — Claude Code/Codex are the agents Listen already targets and their
  native protocols give the best tool/permission fidelity).

- **D4 — Streaming deltas are coalesced before crossing IPC or touching SQLite.**
  The manager accumulates `TextDelta` chunks per assistant message and flushes
  at ~60 ms boundaries and on message end, emitting batched deltas and writing
  the assistant row once it is complete, stopped, or failed. User messages and
  switch boundaries are persisted immediately. On startup any row left
  `streaming` is finalized as failed/stopped so no row stays stuck. Alternatives:
  write every delta (rejected — write amplification and SQLite lock churn);
  keep partial text in memory only (rejected — lost on crash and on restart
  while a background turn finished). Batch emission also avoids webview churn
  when a CLI emits many tiny frames.

- **D5 — Persist sessions in `listen.db` with three create-if-not-exists tables.**
  Extend the baseline schema (the existing no-migration pattern) with:
  - `agent_sessions(id TEXT PK, title, cwd, pinned, created_at, updated_at,
    last_agent, unread)` — one row per conversation.
  - `agent_session_agents(session_id FK CASCADE, agent, transport, native_id,
    resume_cursor, updated_at, PRIMARY KEY(session_id, agent))` — at most one
    latest native handle per agent for the conversation.
  - `agent_messages(id INTEGER PK AUTOINCREMENT, session_id FK CASCADE, seq,
    turn_id, agent, role, blocks_json, status, created_at)` with an index on
    `(session_id, seq)` — ordered typed blocks (text, tool_call, permission,
    error, switch) per message.

  A new session's title starts as a truncation of the first user message and
  can be renamed. Alternatives: separate `agent_chat.db` (rejected — another
  connection/backup surface for no gain); JSON files per session (rejected —
  poor list/pin/unread queries and no cascade delete); porting Orca's
  journal-host database (rejected — append-only journal with compaction and
  cursors is unnecessary for one local UI).

- **D6 — Switching agents keeps one native handle per agent, not Orca's chain.**
  The composer's pending agent is stored with the draft (`localStorage`). On
  the next send the host writes a `switch` boundary block, then runs that
  agent: if `agent_session_agents` holds a native id for that agent it resumes
  it; otherwise it starts a fresh native session and the UI states prior
  context is not carried. Picking another agent while a turn runs stages the
  pick and the UI marks it pending until the turn ends. The last picked agent
  is remembered and preselected for new sessions. This preserves Orca's
  user-visible behavior (switch, resume on switch-back, pending notice) without
  its `providerHandleChain` / fork / adopt machinery. Alternatives: port the
  chain now (rejected — no UI need yet, more states to test); start every
  switch fresh (rejected — loses switch-back context that the agents' own
  session stores already provide).

- **D7 — Catalog is data plus CLI detection.**
  `catalog.rs` defines each agent (id, display name, icon key, transport,
  command, args/env per platform, minimum version, login/install guidance).
  Availability runs the existing PATH resolver, plus a short-timeout
  `<cli> --version` check when a minimum version is declared; results are
  cached and refreshable. Unavailable entries are returned with their reason so
  the picker can show them disabled with guidance. Model selection is deferred;
  each agent's default is used.

- **D8 — Session runtime is independent of the visible page.**
  `AgentChatManager` starts a turn in Tokio and keeps it running when the user
  switches pages or sessions; events are broadcast with `session_id`, so the
  frontend store updates whichever session/list item is affected. Persistent
  protocol processes (Codex/ACP) stay warm for a short idle window (e.g. 5 min)
  after a turn, then are terminated; the next turn resumes via the stored
  native id. One active turn per session; sending is disabled while running
  and the stop action cancels through the protocol first, then kills the child
  after a grace period. App exit kills all children; `kill_on_drop` is a
  backstop.

- **D9 — Frontend is a new feature module and a nav entry.**
  `src/listen/features/agent-chat/` contains:
  - `AgentChatModule.tsx` — page layout (session list + transcript + composer),
    plus empty/installed-empty states.
  - `agentChatStore.ts` — subscribes to the session-list snapshot and
    `ListenAgentChatEvent`, owns streaming buffers (flush coalesced), optimistic
    user message, pending switch, running/unread flags.
  - `composer/` — input, send/stop, `AgentSwitcher` using
    `KiwordDropdownMenu` with installed/disabled entries and install guidance,
    pending-switch notice, folder picker for a new session.
  - `transcript/` — message rows (Markdown via existing `kiwordMarkdown`
    helper), tool call card (collapsible input/output), permission card
    (allow/deny), switch boundary, error row.
  - `session/` — session list grouping/sorting (pinned first, then recency),
    rename/pin/delete actions.
  `ListenApp.tsx` gains a `"agent-chat"` module and nav item. All new copy uses
  `listen.agentChat.*` keys added to every locale; components use Kiword
  primitives and `kw-*` tokens. Alternatives: embed in the existing
  `AgentCommandBar` (rejected — a send-only overlay cannot host a transcript);
  port Orca renderer components (rejected — Electron IPC, Orca state, and
  styling systems conflict with Listen rules).

- **D10 — Workspace and safety boundaries.**
  Each session stores a `cwd` chosen at creation via the existing Tauri dialog
  plugin (defaulting to the user's home directory) and shown in the session
  header; all turns and agent switches use it. Messages are sent over the
  child's stdin, not argv, so large prompts are not constrained by Windows
  command-line limits. Prompts contain only what the user submitted; meeting
  text/audio is never attached automatically. Logs record session id, agent,
  protocol, and error categories, never message bodies; errors that may echo
  input are mapped to actionable categories before display or logging.
  Permission requests are always surfaced to the user; closing or deleting a
  session denies any pending request and stops the turn. Input is validated at
  the command boundary (non-empty, bounded length, cwd exists and is a
  directory).

## Risks / Trade-offs

- [CLI protocol drift across installed versions] → minimum-version gate in the
  catalog, ignore unknown frames, map failures to actionable turn errors; verify
  exact flags (Claude stream-json permission control, Codex app-server methods,
  ACP capability negotiation) against the real CLIs while implementing.
- [Long-lived child processes leak or hang on crash] → kill on app exit,
  idle eviction, graceful protocol cancel then forced kill timeout, and Windows
  no-console spawn flags.
- [Agent tools can modify files in the session folder] → explicit folder picker
  and header display, permission prompts, deny on session close/delete.
- [Losing partial assistant text on crash mid-turn] → periodic coalesced flush
  may be persisted at message end only; startup marks orphaned streaming rows
  as failed, keeping the last persisted content; acceptable for first release.
- [ACP dialect differences across agents] → ship only verified ACP agents first
  and keep dialect-specific args in catalog entries.
- [Large transcripts slow the webview] → keep rendering simple first; virtualize
  only if a real performance issue appears.

## Migration Plan

- Add the new tables to the baseline schema with `CREATE TABLE IF NOT EXISTS`;
  existing `listen.db` files gain them on next open, no data migration and no
  edits to existing tables or command bars.
- Regenerate `bindings.ts` after adding commands/types/events.
- Rollback: remove the nav entry and new module; additive tables and commands
  are unused but harmless. Existing command-bar behavior is untouched.
