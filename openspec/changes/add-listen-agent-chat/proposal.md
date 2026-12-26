# Proposal

## Why

Listen already lets users queue one-off commands into existing Codex and Claude
Code sessions from the agent command bar, but it is send-only: users cannot see
replies, follow up, or hold a conversation with an agent without leaving Listen.
Orca demonstrates a structured agent-session architecture and agent-switcher UI
that turn external coding agents into a first-class in-app chat with one-click
switching between agents. Listen should offer the same: a built-in agent chat
page where a user can pick any installed agent, chat with it (streaming text,
tool calls, approvals), switch agents mid-conversation, and manage sessions.

## What Changes

- Add a standalone **Agent Chat** page (new sidebar entry) with a session list
  and a chat transcript, independent of the existing send-only command bars.
- Add a Rust agent-session host under `listen/agent/` that launches installed
  agent CLIs as child processes, speaks their structured protocols, normalizes
  their events into one message model, streams deltas to the frontend, and
  persists sessions and messages in `listen.db`.
- Support structured protocols in the first release: Claude Code
  (`stream-json`), Codex (`app-server` JSON-RPC), and a generic Agent Client
  Protocol (ACP) adapter driven by a launch-spec catalog so further ACP agents
  can be added by configuration.
- Detect installed agents and expose an agent catalog (display name, icon,
  installed/login state, supported protocols); uninstalled agents are disabled
  with install guidance.
- Provide an in-composer **agent switcher** modeled on Orca's harness switcher:
  pick another agent for the next message, remember the last pick, and resume
  the prior native session when switching back.
- Full session management: create, rename, delete, resume from history,
  background turns with completion state, and stop/cancel an active turn.
- Render streaming assistant text, tool calls and results, permission/approval
  prompts, and error states in the transcript.
- All new UI uses Listen components (`KiwordButton`, `KiwordCard`,
  `KiwordDropdownMenu`, `Modal`) and `kw-*` tokens; all copy goes through
  i18next across every locale.

**Out of scope:** PTY/terminal fallback mode, remote hosts, embedding chat into
meeting detail, WorkBuddy chat (remains copy-only in the command bar), and any
change to upstream handy_core UI.

## Capabilities

### New Capabilities

- `listen-agent-chat`: standalone multi-agent chat in Listen — agent catalog and
  install detection, structured session host and protocol adapters, session
  lifecycle and persistence, transcript rendering, and in-session agent
  switching.

### Modified Capabilities

None. The existing send-only command bars keep their behavior unchanged.

## Impact

- Backend (`handy_core/src-tauri/src/listen/`): new `agent/` module (catalog,
  session host, protocol adapters, event normalization, persistence access);
  `mod.rs` and `lib.rs` register state and Tauri commands/events
  (`#[specta::specta]`), then `bindings.ts` is regenerated.
- Storage: new agent-chat tables added to the create-if-not-exists baseline
  schema in `listen.db` (existing development databases pick them up on open).
- Frontend (`src/listen/features/agent-chat/`): new chat page, session list,
  composer with agent switcher, transcript and tool/permission renderers;
  `src/listen/ui/ListenApp.tsx` gains the navigation entry.
- i18n: new `listen.agentChat.*` keys in every locale file.
- Dependencies: Rust `tokio` feature set widened for stdio/process IO; no new
  native modules. Orca is MIT-licensed; any ported protocol logic carries
  attribution.
- Unchanged: recording/transcription pipeline, existing command-bar backend and
  UI, upstream handy_core features.
