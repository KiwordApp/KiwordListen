# Proposal

## Why

The Home agent command bar can only reach Codex. Users who work in Claude Code
have the same need the Codex bar answers — get an installed skill's instruction,
or a typed command, into a running session without leaving Listen — and the
follow-up the Codex change deferred ("Claude Code and Antigravity adapters") is
exactly this. Claude Code is a reproducible local CLI with an on-disk session
store and a background delivery mode, so the same send-only model applies
without a new delivery channel.

## What Changes

- Extend the existing Home command bar with an agent switch between Codex and
  Claude Code, defaulting to Codex; the target list, the skill set, the skill
  invocation, the input search prefix and the send path all follow the selected
  agent.
- Discover Claude Code sessions from Claude Code's own per-project session store
  under the Claude home, listing each session's id, title and last-updated time,
  newest first.
- Offer only the skills installed for the selected agent: a Codex skill button
  sends its `$<id>` invocation, a Claude Code skill button sends its
  `/skill-name` invocation.
- Search installed skills from the input with a per-agent prefix — `/` for
  Codex, `@` for Claude Code — so the search prefix never equals the invocation
  prefix it fills in.
- Deliver a command to a Claude Code session with
  `claude --bg --resume <sessionId> "<message>"`, which returns once the message
  is accepted.
- Make the send action submit on Enter and copy the command — telling the user to
  paste it in — whenever the bar cannot deliver: a missing CLI, no target, or a
  send the CLI rejected or left unknown.
- Offer exactly the agents the skill install supports as targets — Codex, Claude
  Code and WorkBuddy — instead of a placeholder "Other agent" with no skill
  install behind it. WorkBuddy installs skills but exposes no session list and no
  send command, so it is copy-only: the bar shows the skills installed for
  WorkBuddy and every one of its actions copies the command.
- Keep the Codex behavior unchanged.

**Out of scope:** any receive/echo-back path, MCP-based delivery, launching
sessions, and the Antigravity adapter.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `listen-agent-command-bar`: the bar now targets more than one agent. Its
  skill-offering and input-search requirements generalize to the selected agent,
  and it gains Claude Code session discovery and delivery.

## Impact

- Backend (`handy_core/src-tauri/src/listen/`): a new `claude_bar.rs` module for
  Claude Code session discovery and background delivery, exposing Tauri
  commands; `claude_connect.rs` widens its CLI resolver; `mod.rs` and `lib.rs`
  register the module and commands; `bindings.ts` regenerated.
- Frontend (`src/listen/features/home/`): `AgentCommandBar.tsx` gains the agent
  switch and the per-agent target, skill, search and send behavior.
- i18n: the agent-switch labels and the generalized empty-session and
  not-queued messages added to every locale.
- No change to the Codex path, the skill install flows, or the recording
  pipeline.
