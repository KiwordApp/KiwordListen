# Tasks

## 0. Qualify Claude Code delivery on a real machine

> Blocked: requires a machine with a normal Claude Code install, an existing
> session of disposable content, and a packaged build. Cannot be run in this
> environment; leave unchecked for a real-machine pass.

- [ ] 0.1 Confirm `claude --bg --resume <sessionId> "<message>"` delivers one
  message to that session id and returns once accepted. Record the CLI version
  and the acceptance/rejection signals.
- [ ] 0.2 Confirm the session-store path, the file-name-as-id and the title lines
  (`custom-title` / `ai-title`) match what the bar reads for a session the
  installed CLI created. A developer shell alone does not pass.
- [ ] 0.3 Verify a `/<skill-name>` invocation resolves against a skill installed
  for Claude Code in a disposable session; exclude any skill whose dependencies
  are unmet from verified claims.

## 1. Claude Code session discovery

- [x] 1.1 Add `src-tauri/src/listen/claude_bar.rs` with a `ClaudeSession` type
  (id, name, updated time) and a discovery function that reads
  `$CLAUDE_CONFIG_DIR/projects/<slug>/*.jsonl` (default `~/.claude`), takes the
  file name as the id and the modification time as the recency, and sorts by
  recency descending. Verify: a unit test over a temp store asserts the order and
  the id mapping.
- [x] 1.2 Read the session title from the transcript tail (the last
  `custom-title`, preferred over the last `ai-title`), reading only a bounded
  tail and dropping a partial leading line. Verify: unit tests cover a user
  title, an auto title, a title at the end of a large file, and a title-free
  file.
- [x] 1.3 Expose `list_claude_sessions` as `#[tauri::command] #[specta::specta]`
  returning the sorted sessions, degrading to an empty list when the store is
  missing or unreadable. Verify: unit tests cover a missing store and an empty
  store both returning an empty list without error.
- [x] 1.4 Declare the module in `src-tauri/src/listen/mod.rs`. Verify: `cargo
  check` passes in `handy_core/src-tauri`.

## 2. Send a command with claude --bg --resume

- [x] 2.1 Reuse the Claude Code CLI resolver (`resolve_cli` widened to
  `pub(super)` in `claude_connect.rs`) and run the CLI with no window, separate
  arguments and no shell. Verify: the message reaches the CLI as one argument
  value, untouched.
- [x] 2.2 Validate home, current candidate UUID and nonblank message before
  spawn; bound execution time; map a spawn failure to "CLI unavailable", a
  non-zero exit to "rejected" and a timeout or absent exit code to unknown.
  Verify: unit tests cover the exact args, rejection, unavailable, blank, stale,
  oversized and no-text-leak cases.
- [x] 2.3 Register `list_claude_sessions` and `send_claude_command` in `lib.rs`
  `collect_commands!`. Verify: `cargo check` passes in `handy_core/src-tauri`.

## 3. Regenerate bindings

- [x] 3.1 Run `bun run bindings:generate` in `handy_core/`. Verify:
  `handy_core/src/bindings.ts` gains `listClaudeSessions`, `sendClaudeCommand`,
  `ClaudeSession` and the Claude outcome type, and `bunx tsc --noEmit` passes.

## 4. Home agent command bar — agent switch

- [x] 4.1 Add the agent switch (Codex / Claude Code, default Codex) to
  `AgentCommandBar.tsx`, persisting the choice and disabling it while a send is
  pending. Verify: a component test switches to Claude Code and asserts the
  Claude Code session list is used.
- [x] 4.2 Offer only the selected agent's installed skills (`codexIntact` /
  `claudeCodeIntact`) and send the agent's invocation form (`$<id>` /
  `/<skill-name>`). Verify: a component test asserts a Claude Code skill click
  calls `sendClaudeCommand` with `/<id>`.
- [x] 4.3 Use the agent's search prefix (`/` / `@`) over the same installed
  skills, filling the agent's invocation into the input. Verify: a component
  test searches with `@` under Claude Code.
- [x] 4.4 Route the send to `send_claude_command` (`sessionId`) under Claude Code
  and `send_codex_command` (`threadId`) under Codex, remembering the target per
  agent. Verify: a component test asserts the correct command and args per agent,
  and that switching agents clears the selection.
- [x] 4.5 Verify: `bunx tsc --noEmit` and `bun run lint` pass.

## 5. Localization

- [x] 5.1 Add the agent-switch labels and generalize the empty-session and
  not-queued messages to the selected agent in English and Chinese. Verify:
  matching keys in every locale and that the Codex wording is unchanged.

## 6. Integration verification

> Blocked: requires an already-running Claude Code session and the packaged
> release candidate. Cannot be run in this environment; leave unchecked.

- [ ] 6.1 With a running Claude Code session, open Home, switch to Claude Code,
  select the session, click a skill, and confirm the invocation resolves in that
  session and the bar shows only the send outcome.
- [ ] 6.2 Confirm no command is sent on mount, on switching agents, or on
  changing the target.
- [ ] 6.3 Repeat the qualification matrix with the packaged release candidate and
  record sanitized pass/fail results.

## 7. Report an uninstalled CLI and block that agent

- [x] 7.1 Carry a `cliInstalled` flag on each agent's target list, computed from
  the same resolver its send path uses (`resolve_native_codex` for Codex, the
  shared `resolve_cli` for Claude Code). Verify: `cargo check` passes and the
  flag appears in the regenerated `bindings.ts`.
- [x] 7.2 In `AgentCommandBar.tsx`, when the selected agent's CLI is not
  installed, show a notice naming that agent and disable its command input, send
  action, skill buttons and target selector, keeping the agent switch available.
  Verify: component tests cover a not-installed agent being blocked and
  switching to an installed one clearing the block.
- [x] 7.3 Add the not-installed notice text in English and Chinese. Verify:
  matching keys and unchanged existing wording.

## 8. Group the target list by project

- [x] 8.1 Carry each session's project (the last segment of its working
  directory) on both agents' session types: Codex reads the catalogue's `cwd`
  column, Claude Code parses the `cwd` recorded in the transcript tail, both
  through a shared `last_path_segment` helper. Verify: unit tests cover the
  helper's separator and empty cases and a transcript-derived project.
- [x] 8.2 Group the target list by project in `AgentCommandBar.tsx`, one
  labelled section per project, sections ordered by their most recent session
  and sessions keeping their order inside a section. Verify: a component test
  asserts the section order and the order within a section.
- [x] 8.3 Regenerate bindings and verify `bunx tsc --noEmit`, `bun run lint` and
  the component tests pass.

## 9. Send-or-copy action and Enter to submit

- [x] 9.1 Make the send action and the Enter key one "deliver or copy" action in
  `AgentCommandBar.tsx`: deliver when the bar can, otherwise copy the command via
  the WebView clipboard and tell the user to paste it in. Verify: component tests
  cover Enter sending with a target, and copying with no target, on a rejected
  send and for a copy-only agent.
- [x] 9.2 Keep the command input editable when the selected agent's CLI is not
  installed (supersedes 7.2), so the command can still be copied; the send
  action, skill buttons and target selector stay blocked. Verify: a component
  test shows the input editable and the send action reading Copy.
- [x] 9.3 Offer exactly the skill-install agents — Codex, Claude Code and
  WorkBuddy — in the agent dropdown, dropping the "Other agent" choice. WorkBuddy
  shows its installed skills, hides the target selector, and both its skill
  buttons and the send action copy. Verify: a component test selects WorkBuddy and
  asserts it shows only its installed skills, copies, and sends nothing.
- [x] 9.4 Add the copy-mode labels and messages ("Copy", copied, copy failed,
  the WorkBuddy label and its copy-only hint) in English and Chinese. Verify:
  matching keys and the component tests pass.
- [x] 9.5 Verify: `bunx tsc --noEmit`, `bun run lint` and the component tests
  pass.

## Workflow follow-up

- Archive the change after the project's review requirements are satisfied.
- Verify the archived result.
