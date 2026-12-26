# Tasks

## 1. Rust foundation: module, schema, and event model

- [x] 1.1 Create `handy_core/src-tauri/src/listen/agent/` with `mod.rs`, `event.rs`, and register the module from `listen/mod.rs`; define the normalized `AgentEvent` enum plus the `AgentAdapter` trait (`start_turn`, `cancel_turn`, `answer_permission`, `shutdown`) and the serialized event payload types with `specta::Type`. Verify: `cargo check` in `handy_core/`.
- [x] 1.2 Extend `BASELINE_SCHEMA_SQL` in `handy_core/src-tauri/src/listen/storage.rs` with the `agent_sessions`, `agent_session_agents`, and `agent_messages` tables and the `(session_id, seq)` index, all `CREATE TABLE IF NOT EXISTS`; add `TODO`-free store methods for session CRUD, message append/list, native-handle upsert, pin/unread, and startup finalization of orphaned `streaming` rows. Verify: `cargo check` plus a focused unit test against a temporary database proving schema creation is idempotent and cascade delete removes messages.
- [x] 1.3 Define command-boundary validation helpers for the new agent commands (non-empty prompt, bounded message length in UTF-16 units consistent with `claude_bar.rs`, `cwd` exists and is a directory) and log helpers that record session id, agent, protocol, and error category only. Verify: unit tests covering each rejection path.

## 2. Agent catalog and CLI detection

- [x] 2.1 Implement `catalog.rs` with the first-release agent entries (Claude Code via `claude-sdk` stream-json, Codex via `codex-app-server`, and the verified ACP set: Gemini CLI, OpenCode, Qwen Code — Claude Code and Codex are native-only, matching Orca's `ACP_LAUNCH_SPECS` which excludes them) holding id, display name, icon key, transport, command, args/env, minimum version, and install/login guidance; add ACP launch specs adapted from Orca's `ACP_LAUNCH_SPECS` with attribution to the MIT-licensed project. Verify: unit tests assert every entry has non-empty id/command/guidance and unique ids.
- [x] 2.2 Add availability detection reusing `claude_connect::resolve_cli`, with a short-timeout `<cli> --version` minimum-version check when declared, cached per process and refreshable through the command layer; return unavailable entries with a reason code and guidance instead of dropping them. Verify: unit tests for parsing version output and mapping missing binary / low version to reasons; `cargo check`.
- [x] 2.3 Expose the catalog and availability refresh as `listen_agent_list_catalog` / `listen_agent_refresh_catalog` commands with `#[tauri::command]` and `#[specta::specta]`. Verify: `cargo check`.

## 3. Session manager and runtime lifecycle

- [x] 3.1 Implement `manager.rs` with `AgentChatManager` as Tauri-managed `Arc` state: `session_id -> SessionRuntime` map (child handle, active turn, cancel handle, pending permission responder), one active turn per session, background Tokio turns independent of the visible page, and a per-session `seq` counter. Verify: `cargo check` plus unit tests for "second send while running is rejected".
- [x] 3.2 Implement turn orchestration: persist user message immediately, route the selected agent through the adapter, map `AgentEvent`s to persisted rows and coalesced (~60 ms) `ListenAgentChatEvent` batches, write the assistant row on completion/stop/failure, and finalize `streaming` rows on startup. Verify: unit tests with a fake adapter covering a full turn, failure, and cancellation; `cargo check`.
- [x] 3.3 Implement lifecycle safeguards: graceful protocol cancel then forced kill after grace period, idle eviction of long-lived Codex/ACP children with transparent resume, kill-all on app exit, and denying pending permissions + stopping the turn on session close/delete. Verify: `cargo check` and focused unit test for cancel escalation state.

## 4. Protocol adapters

- [x] 4.1 Implement `adapters/claude.rs`: one process per turn via `claude --output-format stream-json --verbose` with stdin prompt delivery, `--resume <native_id>` when stored, `system` init frame to capture the native id, mapping of `assistant` / `user` / `stream_event` / `result` frames to `AgentEvent`, permission control via bidirectional stream-json when supported (conservative mode + transcript notice otherwise), and cancellation by terminating the child. Verify: unit tests for frame mapping against captured fixtures; manual smoke with the installed `claude` CLI.
- [x] 4.2 Implement `adapters/codex.rs`: long-lived `codex app-server` JSON-RPC over stdio per session (`initialize`, `thread/start`, `thread/resume`, `turn/start`, interrupt), thread id as native id, server approval requests mapped to `PermissionRequested` with responses sent back. Verify: unit tests for JSON-RPC request/response and approval mapping against fixtures; manual smoke with the installed `codex` CLI.
- [x] 4.3 Implement `adapters/acp.rs`: generic NDJSON JSON-RPC over stdio child (`initialize`, `session/new`, `session/load` when advertised, `session/prompt`, `session/cancel`, `session/update` notifications, `session/request_permission`), driven entirely by catalog launch specs and capability negotiation, unknown frames ignored. Verify: unit tests for message framing, capability gating, and permission round-trip; manual smoke with at least one verified ACP agent.
- [x] 4.4 Add adapter routing in `adapters/mod.rs` choosing the adapter from the catalog entry's transport and forwarding shutdown to all children. Verify: unit tests for transport dispatch and unknown transport error; `cargo check`.

## 5. Tauri command and event surface

- [x] 5.1 Expose session commands (create with `cwd`, list, rename, pin, delete, send message with optional agent switch, stop turn, answer permission) as `listen_agent_*` commands and one `ListenAgentChatEvent` `tauri_specta::Event` carrying session id, turn id, `seq`, and typed event payload; register them in `handy_core/src-tauri/src/lib.rs` and `listen::init`. Verify: `cargo check`.
- [x] 5.2 Run `bun run bindings:generate` in `handy_core/` and confirm the new commands, event, and payload types appear in `handy_core/src/bindings.ts`. Verify: `bunx tsc --noEmit` in the repository root.
- [x] 5.3 Ensure `tokio` features in `handy_core/src-tauri/Cargo.toml` cover the process/IO/timer needs of the adapters without adding new crates unless required. Verify: `cargo check`.

## 6. Frontend store and module shell

- [x] 6.1 Create `src/listen/features/agent-chat/agentChatStore.ts`: session-list snapshot, `ListenAgentChatEvent` subscription with coalesced streaming buffers, optimistic user message, pending switch state, running/unread flags, and error state; strict TypeScript without `any`. Verify: `bunx tsc --noEmit`.
- [x] 6.2 Create `AgentChatModule.tsx` with the three-pane layout (session list, transcript, composer), empty state with agent installation guidance when no agent is available, and loading/error states using `KiwordButton` / `KiwordCard` and `kw-*` tokens only. Verify: `bunx tsc --noEmit` and `bun run lint`.
- [x] 6.3 Add the `"agent-chat"` module to `ListenModule` and `NAV_ITEMS` in `src/listen/ui/ListenApp.tsx` with a lucide icon, i18n label, and content branch rendering `AgentChatModule`. Verify: `bunx tsc --noEmit`.

## 7. Composer and in-session agent switcher

- [x] 7.1 Build the composer: text input, send (disabled when empty or a turn is running), stop button for a running turn, keyboard submit, and folder picker for a new session defaulting to the home directory with the chosen `cwd` shown in the session header. Verify: `bunx tsc --noEmit` and `bun run lint`.
- [x] 7.2 Build `AgentSwitcher` using `KiwordDropdownMenu`: grouping by transport/availability, disabled entries showing reason + install/login guidance, remembered last pick (`localStorage`) preselecting new sessions, staged pick during a running turn with a pending notice, and applied-on-next-send behavior with a switch boundary shown in the transcript. Verify: `bunx tsc --noEmit` and `bun run lint`.

## 8. Transcript rendering

- [x] 8.1 Build message rows: user and assistant text with Markdown via the existing `kiwordMarkdown` helper, streaming caret/append, error row with actionable message, stopped state, and switch boundary row. Verify: `bunx tsc --noEmit` and `bun run lint`.
- [x] 8.2 Build the collapsible tool-call card (name, collapsible input/output, error styling) and the permission card (title/detail/options, allow/deny sending the answer back, pending state until answered or stopped) using `KiwordCard` / `KiwordButton` and `kw-*` tokens. Verify: `bunx tsc --noEmit` and `bun run lint`.

## 9. Session management UI

- [x] 9.1 Build the session list: pinned-first then recency sorting, title (first-message truncation or renamed), agent badge, updated time, running/background indicator, and unread marker cleared on open. Verify: `bunx tsc --noEmit` and `bun run lint`.
- [x] 9.2 Implement create, rename, pin/unpin, delete (with `Modal` confirmation warning that messages and the running turn are removed), and restore-on-restart. Verify: `bunx tsc --noEmit` and `bun run lint`.

## 10. Internationalization and end-to-end verification

- [x] 10.1 Add all `listen.agentChat.*` keys (nav label, empty states, composer, switcher, guidance, transcript, permissions, session actions, errors, switch notice) to every locale in `handy_core/src/i18n/locales/*/translation.json`; fall back to English text where translation is not yet available so no key renders raw. Verify: script or grep check that every locale contains the full key set.
- [x] 10.2 Run cross-layer verification: `bunx tsc --noEmit`, `bun run lint`, and `cargo check` in `handy_core/`; confirm existing `AgentCommandBar` behavior and bindings are unaffected. Verify: all three commands pass.
- [ ] 10.3 Manual end-to-end smoke with at least Claude Code and one other installed agent: create a session with a folder, stream a reply, expand a tool call, answer a permission request, stop a running turn, rename/pin/delete, restart the app and resume, switch agents mid-conversation and switch back to confirm native resume. Verify: recorded pass/fail notes for each scenario.
