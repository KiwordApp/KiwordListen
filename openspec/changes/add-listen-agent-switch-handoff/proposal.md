# Proposal

## Why

Switching to a different agent mid-conversation currently starts that agent
fresh: its transcript is visible to the user, but the new agent receives only
the latest message and has no idea what was discussed before. Users must
re-explain context every time they hand work from one agent to another.
Orca solves this with a budgeted text handoff built from the shared transcript;
Listen's `agent_messages` table already holds everything needed to do the same
without adopting an append-only journal or changing the storage model.

## What Changes

- When a turn switches to a different agent that has no native session to
  resume, prepend a bounded excerpt of this conversation's own prior transcript
  to the prompt sent to that agent. The user's stored message and visible
  transcript stay unchanged.
- Keep the handoff one-shot per fresh agent: once the target agent produces a
  completed reply, later turns no longer carry the excerpt; if the switch turn
  fails before that, the next turn to the same agent carries it again.
- Mark the switch boundary with whether prior context was handed over, so the
  user can see that the previous conversation was shared with the new agent.
- Commit the switch boundary row and the `last_agent` update in one SQLite
  transaction so a crash cannot leave a half-committed switch or produce a
  duplicate boundary.
- Explicitly out of scope: Orca's append-only journal, event sourcing,
  leases/fences, rewind/branching, queued cards, tool-output storage changes,
  and a user setting to disable handoff.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `listen-agent-chat`: agent switching gains a bounded prior-context handoff
  for fresh agents, the switch boundary discloses it, and switch commit becomes
  atomic. This extends the in-flight capability introduced by
  `add-listen-agent-chat`.

## Impact

- Backend (`handy_core/src-tauri/src/listen/agent/`): new pure `handoff` module
  that builds the excerpt from stored messages; `manager.rs` send path injects
  it when switching to an agent without a native handle; `event.rs`
  `MessageBlock::Switch` gains an optional `handoff` field; `store.rs` gains an
  atomic switch-commit helper used by `manager.rs`.
- Bindings: `handy_core/src/bindings.ts` regenerated after the `MessageBlock`
  change.
- Frontend (`src/listen/features/agent-chat/Transcript.tsx`): switch boundary
  renders the handed-over variant; new `listen.agentChat.transcript.*` i18n
  keys across locales.
- Storage: no schema change; the existing `agent_messages` and
  `agent_sessions` tables are sufficient.
- Unchanged: existing agent adapters, catalog, native-handle resume behavior,
  recording/transcription pipeline, and upstream handy_core features.
