# Tasks

## 0. Qualify packaged Windows delivery before building the full UI

> Blocked: requires a clean Windows machine with a normal Codex Desktop install and a packaged build. Cannot be run in this environment; leave unchecked for a real-machine pass.

- [ ] 0.1 Exercise a minimal packaged Listen sender on clean Windows using a normal Codex Desktop installation and disposable conversations. Record Windows, desktop and CLI versions, native executable route and acceptance/rejection signals. A developer shell or fake runner alone does not pass.
- [ ] 0.2 Use two same-title threads in different test projects. Submit distinct synthetic markers while the target is idle, replying and holding a draft. Verify exactly one intact marker in the selected thread, none in the other and no draft changes. Record what happens for closed, archived and missing targets without resuming or switching threads. Stop full UI work if the supported route cannot meet these conditions.
- [ ] 0.3 Verify that `codex queue` resolves an explicit `$<id>` invocation for meeting recap (test meeting plus authorized MCP) and learning mind map (bundled script plus synthetic materials). Confirm the intended meeting is summarized and the expected offline output opens; also test missing permissions/resources. Record which invoked workflows qualify and exclude unsuccessful ones from verified claims.

## 1. Codex session discovery

- [x] 1.1 Add `src-tauri/src/listen/agent_bar.rs` with a `CodexSession` type (id, name, updated time) and a discovery function that reads the `local_thread_catalog` table in `$CODEX_HOME/sqlite/codex.db` (falling back to `~/.codex`), keeps only locally resumable threads, and sorts by recency descending. Verify: a unit test over a temp catalogue asserts the sort order and that remote and missing threads are skipped.
- [x] 1.2 Expose `list_codex_sessions` as a `#[tauri::command] #[specta::specta]` returning the sorted sessions, degrading to an empty list when the catalogue is missing or unreadable. Verify: unit tests cover a missing file and an empty catalogue both returning an empty list without error.
- [x] 1.3 Declare the module in `src-tauri/src/listen/mod.rs`. Verify: `cargo check` passes in `handy_core/src-tauri`.

## 2. Send a command with codex queue

- [x] 2.1 Implement native-only, capability-checked `codex queue` using separate arguments and no shell, wrapper or resume option. Verify missing/unsupported CLI guidance and exact Unicode, multiline and quoted payloads in the packaged runner; oversized input must not be truncated.
- [x] 2.2 Validate home, current candidate UUID and nonblank message before spawn. Bound execution time and map results per design D8. Test definite rejection, delayed completion, timeout and ambiguous exit; verify no fallback, replay, raw output or message-bearing logs even when a synthetic error echoes input.
- [x] 2.3 Register `list_codex_sessions` and `send_codex_command` in `lib.rs` `collect_commands!`. Verify: `cargo check` passes in `handy_core/src-tauri`.

## 3. Regenerate bindings

- [x] 3.1 Run `bun run bindings:generate` in `handy_core/`. Verify: `handy_core/src/bindings.ts` gains `listCodexSessions`, `sendCodexCommand`, and the `CodexSession` type, and `bunx tsc --noEmit` passes.

## 4. Home agent command bar

- [x] 4.1 Add an `AgentCommandBar` component under `src/listen/features/home/` rendering the session selector, skill buttons, text input, and send action with `KiwordButton`/`KiwordCard` and `kw-*` tokens. Verify: a component test renders all four parts.
- [x] 4.2 Source installed skills from the existing catalog store — catalog and custom skills whose `registrations[id].codexIntact` is true, hiding anything else — and have a skill click send its `$<id>` invocation in one click. Verify: a component test asserts the skill click calls `sendCodexCommand` with `$<id>` and that an uninstalled skill has no button.
- [x] 4.3 Implement the typed send path and the disabled states: send is disabled while the input is empty and while no target session is selected, and the selector shows an empty state when there are no sessions. Verify: a component test asserts the disabled states and the empty-state rendering.
- [x] 4.4 Keep the target visible and restore only an exact home/ID match. Test duplicate titles, reordered rows, a removed ID and a changed home; assert no unintended selection or send.
- [x] 4.5 Show queued, not queued or unknown for the original target. Test rapid double activation, switching selection or editing a draft during a pending send, timeout and manual retry; assert one initial submission, no automatic retry, preserved drafts and no fetched reply.
- [x] 4.6 Dock the bar to the bottom of `HomeModule`'s list view so it floats over `HistoryModule` without taking a block out of the content area: the selector opens upward, the list keeps bottom room to clear the bar, and the bar hides while a meeting detail is open. Leave the dictation view unchanged. Verify: `bunx tsc --noEmit` and `bun run lint` pass, and the dictation view is visually unchanged.

## 5. Localization

- [x] 5.1 Localize controls, setup guidance, empty selection and all three outcomes in English and Chinese. Verify matching keys, keyboard-accessible labels and that unknown status advises checking the target before retry, never claiming execution.

## 6. Integration verification

> Blocked: requires an already-running Codex session and the packaged release candidate. Cannot be run in this environment; leave unchecked for a real-machine pass.

- [ ] 6.1 With an already-running Codex session, open Home, select the session, click a skill, and confirm the invocation resolves in that session and the bar shows only the send outcome. Verify: observed delivery in the session plus a send-only result in the bar.
- [ ] 6.2 Confirm no command is sent when the bar mounts or when the target session changes. Verify: observe the session receives nothing on mount or on selector change.
- [ ] 6.3 Repeat the qualification matrix with the packaged release candidate and actual toolbar. Record sanitized pass/fail results, CLI/Desktop versions, supported install route and verified Skills. Block Beta for wrong target, duplicate delivery, overwritten draft or an unverified transport; do not publish a Skill execution claim based only on queue acceptance.

## Workflow follow-up

- Archive the change after the project's review requirements are satisfied.
- Verify the archived result.
