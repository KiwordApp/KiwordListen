# Design

## Context

See proposal.md — Why. The constraints that shape the approach:

- Home is the in-app module (`src/listen/features/home/HomeModule.tsx`) that renders the finished-session list (`HistoryModule`) and the dictation view. `ListenApp.tsx` owns navigation.
- Skills already have a catalogue pipeline: the `listen_skill_snapshot` command feeds `skillCatalogStore.ts` (catalog skills, user custom skills, and per-agent `registrations` with an `intact` flag per agent).
- The Rust side already shells out to agent CLIs for MCP registration in `src-tauri/src/listen/claude_connect.rs`: `resolve_cli` finds a binary on `PATH`, `run_client_cli` runs an argv vector with `CREATE_NO_WINDOW`, and tests drive the flows through a scripted runner instead of the real binary.
- Codex, verified on this machine (codex-cli 0.175.0):
  - `codex queue --thread <UUID|session name> --message <TEXT>` queues one message into an existing session; `--resume` is optional.
  - Sessions are catalogued in `local_thread_catalog`, a table in `$CODEX_HOME/sqlite/codex.db` (default `~/.codex`): `thread_id`, `display_title`, `source_recency_at`, `source_kind`, `cwd`, `missing_candidate`. The Codex desktop app reads this store for its Recents list.
  - Rollout transcripts live at `sessions/<Y>/<M>/<D>/rollout-*.jsonl.zst` (zstd-compressed).

## Goals / Non-Goals

**Goals:**

- Queue user-chosen text by thread identity; neither the catalogue nor a CLI acknowledgement proves that a window is open or a turn ran.
- Keep session discovery and sending isolated so a Claude Code or Antigravity adapter can be added later without changing the bar's shape.

**Non-Goals:**

- Receiving, echoing, or rendering the agent's reply.
- Launching or managing agent sessions; the user's session is assumed to be running.
- Streaming or partial delivery; a send is one complete message.

## Decisions

- **D1 — Codex-specific commands, no adapter framework yet.** Add two commands (`list_codex_sessions` and `send_codex_command`) in a new `src-tauri/src/listen/agent_bar.rs`, implemented directly against Codex. Alternatives: a per-agent trait with a registry (rejected — one adapter does not justify the abstraction; the repo's simplicity rule forbids speculative layers). The selector and send path are the extension points: a second agent adds sibling commands, not a rewrite.
- **D2 — Discover sessions from Codex's local thread catalogue, not the rollout files or the legacy session index.** Open `$CODEX_HOME/sqlite/codex.db` (falling back to `~/.codex`) read-only and read `local_thread_catalog` in the same order as the desktop Recents list (`source_recency_at` descending), keeping only locally resumable threads: `missing_candidate = 0` and a non-null `cwd`. Alternatives: `$CODEX_HOME/session_index.jsonl` (rejected — it also lists Codex's internal `Guardian review` subagent threads and contains remote ChatGPT threads, so its contents and order do not match what the user sees in Recents); scan `sessions/**/rollout-*.jsonl.zst` (rejected — requires zstd decoding and duplicates data the catalogue already holds).
- **D3 - Use a qualified native Windows executable.** Confirm `queue` capability and run the verified executable directly, with a validated thread UUID and the unmodified text as separate argument values (`CREATE_NO_WINDOW`). Do not reuse the existing `.cmd` fallback, shell wrappers, `--resume`, keyboard simulation or clipboard delivery. Unsupported installations get setup guidance. Test the actual GUI process environment, not just a developer terminal.
- **D4 — Reuse the existing skill data and send a native invocation, not a body.** "Installed skills" are the skills whose `registrations[id].codexIntact` is true, which covers both catalogue skills and the user's custom skills and is the same signal the Skills picker uses; anything else is hidden so a click always resolves. A skill button sends the `$<id>` invocation string — the form Codex resolves against its installed skills — matching the Skills picker's convention, not the skill's `SKILL.md` body.
- **D5 — Dock the bar to the bottom of the list view in `HomeModule`.** The bar floats over the lower edge of `HistoryModule` (a two-row panel: the installed-skill shortcuts, with a Skills-plaza shortcut pinned to the row's end, on top; the target selector, the text input and the send action on one line below), so it never takes a block out of the content area; the session popup opens upward. The list reserves bottom room so its last row clears the bar. It appears only on the first-level list view — not in the dictation view and not while a meeting detail is open, where it would cover the transcript. The plaza shortcut reuses the shell's existing `onOpenSkills` callback, the same one the Skills picker uses. The send outcome floats above the bar and clears itself after a few seconds, so it never takes a row inside the bar nor stays on screen.
- **D6 - Bind selection to the Codex home and full thread UUID.** Persist only the target identity in local preferences. Resolve it against current candidates before restoring and recheck it before spawning; freeze target and payload at the click. A mismatch blocks sending. Render a distinguishing label for duplicate titles — the last-updated time, falling back to the short id when the time is unavailable — and attribute asynchronous feedback to the submitted target, not the currently visible row.
- **D7 — Regenerate bindings.** The new commands are annotated `#[tauri::command]` and `#[specta::specta]`, so `bun run bindings:generate` must run in `handy_core/` after they land.
- **D8 - Bound the wait, not the user's message.** Guard concurrent activation before submitting. Spawn off the UI thread with a finite timeout and clean up the process on timeout. Map verified acceptance to queued, pre-spawn failure or documented rejection to not queued, and any ambiguous post-spawn result to unknown. Do not replay. Preserve drafts, including edits made while waiting; use localized error categories instead of raw process output. Keep command text, CLI arguments and stdout/stderr out of application logs and telemetry.
- **D9 — Search the same installed skills from the input with a leading `/`.** The query filters the same `codexIntact` list the buttons offer (matched by id or name), so a picked skill always resolves. Picking drops that skill's `$<id>` invocation into the input rather than sending at once, so the user can add their own words before pressing Send; a `/` never reaches the agent as text, and sending stays disabled while the input is a bare query. Arrow keys move the highlight, Enter fills it, and Escape dismisses the list for a literal slash. Alternatives: a separate search field (rejected — the input is already the bar's single command focus) or sending the skill straight from the list (rejected — it would leave no room to add instructions).

## Risks / Trade-offs

- [The Codex thread catalogue is an internal SQLite store and its shape may change] → Keep the query and its column mapping in one function, degrade to the empty state on any open or query failure, and never let a discovery failure block the rest of the app.
- [Text can exceed Windows argument limits] Reject before launch when known, or classify a spawn failure without echoing the body; never truncate or split a single action.
- [A catalogued thread may be closed or archived] Show candidates without a live indicator. Record actual behavior for closed and archived targets during qualification; no fallback, launch or resume.
- [A Skill may require bundled scripts or MCP permissions] The `$<id>` invocation defers to whatever the installed skill needs; qualify that its dependencies are met on the supported desktop setup before describing the Skill as verified. Do not advertise an unverified Skill.
- [Only Codex is covered] → Claude Code and Antigravity need their own adapter; the bar's selector and send path are the documented extension points.

## Migration Plan

Before investing in the full UI, qualify a minimal packaged Listen sender on clean Windows with Codex Desktop. Record the exact desktop/CLI versions, native installation route, outcomes and limitations using disposable threads and synthetic data. Block the Beta for any wrong target, duplicate send, modified desktop draft or unqualified transport. Publish supported Skill results separately from transport compatibility. No data migration; withdrawing the bar does not affect recordings or the Skills library.

## Open Questions

- The catalogue truncates long `display_title` values; the id is the stable key, so display truncation is cosmetic and can be settled during implementation.
