# Design

## Context

See `proposal.md` for motivation. Current implementation facts that shape the
approach:

- `handy_core/src-tauri/src/listen/agent/manager.rs` `send_message_with_options`
  computes `switched = session.last_agent != agent_id`, appends a
  `MessageBlock::Switch` row, appends the user and streaming assistant rows,
  then updates `agent_sessions.last_agent`. The switch boundary and `last_agent`
  are two separate SQLite operations.
- Each adapter emits a native session id, persisted per `(session, agent)` in
  `agent_session_agents`. `send_message_with_options` reads that handle before
  creating the turn: `native_id.is_some()` means the target agent resumes its
  own session (the switch block records `resumed: true`).
- The prompt sent to the adapter is assembled by `adapter_prompt(prompt,
  attachments)` and is independent from the stored user message.
- Orca's equivalent (`structured-agent-session-provider-handoff.ts` in the
  reference checkout) builds a budgeted excerpt from its journal. We keep our
  three-table store and reuse `agent_messages` directly.

## Goals / Non-Goals

**Goals:**

- Give a fresh agent the same background a human would get by reading the
  transcript, bounded and clearly framed as background.
- Keep the stored transcript identical to what the user wrote.
- Make switch boundaries self-describing and crash-safe without schema changes.

**Non-Goals:**

- No append-only journal, event sourcing, fences/leases, or rewind support.
- No tool arguments/outputs in the excerpt, no images or binary data.
- No user setting to disable handoff in this change.
- No change to same-agent turns or to resumed-agent turns.

## Decisions

- **Trigger condition is derived from stored messages, not a new column.**
  A turn carries the handoff when all of these hold: the conversation's last
  `Switch` block targets the current agent with `resumed == false`, no assistant
  message with `status == Complete` and at least one `Text`/`ToolCall` block
  exists after that switch row, and the conversation has prior user/assistant
  text. Rationale: a stateless derivation keeps `agent_sessions` unchanged and
  automatically re-applies the excerpt after a failed switch turn, then stops
  once the new agent replies. Alternative: a persisted `handoff_pending` flag —
  rejected because it needs migrations and cleanup on every failure path.

- **The excerpt is a pure function over `Vec<StoredAgentMessage>`.**
  New module `listen/agent/handoff.rs` with `build_handoff_context(messages)`:
  - Sources: prior `User` messages (`Text`, plus `Attachment` rendered as a
    name-only line) and prior `Assistant` messages (`Text`, plus `ToolCall`
    rendered as a one-line `[tool] <name> — completed/failed` summary without
    input/output). `Permission`, `Error`, `Notice`, and `Switch` blocks are
    skipped; non-`Complete` messages are skipped.
  - Budget: 24,000 characters total, 4,000 characters per message, middle
    truncation with an omission marker, and a global omission marker when
    history is dropped.
  - Priority: first user message, latest user message, latest assistant reply,
    then remaining messages newest-first; final output is restored to
    chronological order.
  - Framing: Orca-style preamble/closer marking the block as background
    context, not a new request (MIT attribution in the module comment).
  Alternatives: reusing the transcript renderer (too much UI-specific logic);
  storing the excerpt in the database (duplicates content and leaks into
  transcript).

- **Injection happens at the adapter boundary only.**
  `send_message_with_options` computes `request_prompt = adapter_prompt(...)`
  and, when the handoff condition holds, wraps it as `handoff + "\n\n" +
  request_prompt`. The stored `NewAgentMessage` keeps the original `prompt`.
  The `Switch` block gets a new `handoff: bool` field (`#[serde(default)]` for
  old rows) recording whether the excerpt was injected.

- **Switch commit becomes one storage transaction.**
  Add `StorageManager::append_agent_switch(msg, new_agent)` that, in a single
  `transaction` closure, computes the next `seq`, inserts the switch row,
  updates `agent_sessions.last_agent` and `updated_at`. Refactor the existing
  insert body into a private helper shared with `append_agent_message`.
  Alternative: keep two calls and rely on ordering — rejected because a crash
  between them leaves a duplicate boundary on the next send.

- **Transcript label is additive UI.**
  `Transcript.tsx` `SwitchBoundary` renders `switchHandoff` (new i18n key)
  when `!resumed && handoff`, `switchResumed` when resumed, otherwise the
  existing `switchFresh`. Old persisted rows decode with `handoff = false` and
  render unchanged.

## Risks / Trade-offs

- [Sending prior transcript to a third-party CLI could surprise users] → The
  switch boundary now states that context was carried over; the excerpt is
  limited to this conversation, text plus tool names only, and is never logged.
- [Very long histories could exceed small model context windows] → Fixed
  24,000-character cap with prioritized selection and omission markers.
- [Heuristic "completed reply" may re-send the excerpt if an agent replies
  without a `Complete` status] → Consistent with failure semantics; the excerpt
  stops as soon as a completed reply exists. Native-handle resume already
  prevents handoff on later switches back.
- [Adding `handoff` to `MessageBlock::Switch` changes generated bindings] →
  Field is optional with a serde default; regenerate `bindings.ts` and keep the
  frontend switch union compatible.

## Migration Plan

No database migration: the change adds no tables or columns. `blocks_json` is
tagged enum JSON; older rows without `handoff` decode to `false` through
`#[serde(default)]`, and older builds ignore the extra field by serde's default
unknown-field behavior. Rollback is a code revert.
