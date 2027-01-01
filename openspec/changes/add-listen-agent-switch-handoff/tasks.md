# Tasks

## 1. Handoff excerpt builder

- [x] 1.1 Add `handy_core/src-tauri/src/listen/agent/handoff.rs` with a pure `build_handoff_context(messages: &[StoredAgentMessage]) -> Option<String>` that selects prior complete messages, renders user/assistant text, attachment names, and tool-call name/outcome summaries, and wraps the result in the preamble/closer framing; register the module in `listen/agent/mod.rs` and verify `cargo check` passes.
- [x] 1.2 Implement the 24,000-character budget, 4,000-character per-message middle truncation, omission markers, and priority order (first user, latest user, latest assistant, then newest-first, restored to chronological order) in `handoff.rs`; verify with unit tests covering oversized history, long single message, priority retention, and empty history.
- [x] 1.3 Add unit tests proving excluded content never appears (switch boundaries, permissions, errors, notices, non-complete messages, tool inputs/outputs); verify `cargo test --lib listen::agent::handoff` passes.

## 2. Switch detection and prompt injection

- [x] 2.1 Add an optional `handoff: bool` field (default `false`) to `MessageBlock::Switch` in `listen/agent/event.rs`; verify `cargo test --lib listen::agent::store` still decodes legacy switch JSON and `bun run bindings:generate` succeeds in `handy_core/` with updated `src/bindings.ts`.
- [x] 2.2 Add a manager helper that, before appending the new rows, inspects stored messages to decide whether the handoff applies: last `Switch` block targets the current agent with `resumed == false`, no completed assistant reply with text or tool-call blocks exists after it, and `build_handoff_context` returns content; verify with unit tests for fresh switch, resumed switch, failed switch retry, and post-reply follow-up.
- [x] 2.3 In `send_message_with_options`, prepend the excerpt to `request_prompt` only when the helper says yes, leave the stored user message unchanged, and set the `Switch` block's `handoff` flag from the same decision; verify with a manager test asserting the adapter receives the excerpt while the stored user blocks contain only the user's text, and that resumed turns receive no excerpt (`cargo test --lib listen::agent::manager`).

## 3. Atomic switch commit

- [x] 3.1 Refactor the message insert in `listen/agent/store.rs` into a private helper usable inside a transaction, add `append_agent_switch(msg, new_agent)` that inserts the switch row and updates `agent_sessions.last_agent` plus `updated_at` in one transaction, and make `manager.rs` use it instead of the two separate calls; verify with a store test that both effects are present after one call and `cargo test --lib listen::agent::store` passes.
- [x] 3.2 Confirm `set_agent_session_last_agent` has no remaining callers in the switch path and remove it if unused; verify `cargo check` reports no dead-code warnings for it.

## 4. Transcript disclosure and i18n

- [x] 4.1 Extend `SwitchBoundary` in `src/listen/features/agent-chat/Transcript.tsx` to render a new `listen.agentChat.transcript.switchHandoff` label when the block is not resumed but carries `handoff: true`, keeping `switchResumed` and `switchFresh` for the other cases; verify legacy switch blocks without the field still render as fresh.
- [x] 4.2 Add `listen.agentChat.transcript.switchHandoff` to every locale file under `handy_core/src/i18n/locales/*/translation.json` (human wording for `en`, `zh`, `zh-TW`; English fallback elsewhere) and verify with a key-parity script that all locale files contain the key.
- [x] 4.3 Run `bunx tsc --noEmit` and `bun run lint` in `handy_core/` and verify both pass with the updated bindings and component.

## 5. Integration verification

- [x] 5.1 Run `cargo test --lib listen::agent` in `handy_core/src-tauri` and verify all agent tests (catalog, availability, store, manager, handoff) pass.
- [ ] 5.2 Manually exercise a conversation switching from Agent A to a fresh Agent B: verify the boundary shows context carried over, Agent B's first reply reflects prior content, the visible user message is unchanged, and a follow-up after the reply carries no excerpt.
