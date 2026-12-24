# Design

## Context

See proposal.md — Why. This change extends the capability introduced by
`add-listen-agent-command-bar`. The constraints that shape it:

- The bar is `src/listen/features/home/AgentCommandBar.tsx`; its backend is
  `src-tauri/src/listen/agent_bar.rs`, which discovers Codex sessions from the
  Codex thread catalogue and queues text with `codex queue`.
- Claude Code is already shelled out to elsewhere: `listen/claude_connect.rs`
  resolves the `claude` CLI on PATH (`resolve_cli`) and runs it without a console
  window. This change reuses that resolver.
- Claude Code, verified on this machine:
  - Sessions live at `~/.claude/projects/<slug>/<sessionId>.jsonl` — one file
    per session, the file name is the session UUID, the directory slug is the
    project path.
  - The title is recorded inside the transcript as a `{"type":"custom-title",
    "customTitle":...}` (user-set) or `{"type":"ai-title","aiTitle":...}` line.
    A transcript can be very large, so the title is read from the file tail.
  - `CLAUDE_CONFIG_DIR` overrides the `~/.claude` home.
  - `claude --bg --resume <sessionId> "<message>"` hands one message to the
    session and returns as soon as it is accepted (`--bg`/`--background`) — the
    closest analogue to `codex queue`'s "accepted, not necessarily executed".

## Goals / Non-Goals

**Goals:**

- One bar, two agents: the Codex path is untouched and the Claude Code path is a
  sibling of it, not a rewrite.
- Keep the send-only contract: report acceptance, never fetch a reply, launch a
  session or repeat a submission.

**Non-Goals:**

- Receiving or rendering replies; launching sessions; streaming delivery.
- Changing Codex behavior.

## Decisions

- **D1 — An agent switch on the existing bar, not a second bar.** The bar keeps
  one session selector, one skill strip, one input and one send action; a
  dropdown selects the agent — Codex or Claude Code, defaulting to Codex — so a
  further agent becomes another entry in the list, not another control on the
  row. Switching reloads the target list for that agent and clears the
  selection, because a Codex thread id is meaningless to Claude Code and vice
  versa. Alternatives: a second bar (rejected — duplicates the whole surface), a
  row of `KiwordButton`s (rejected — it does not scale as agents are added), or a
  per-agent module registry (rejected in the Codex change as a premature
  abstraction).
- **D2 — Discover Claude Code sessions from its own session store.** Read
  `$CLAUDE_CONFIG_DIR/projects/<slug>/*.jsonl` (default `~/.claude`): the file
  name is the stable session id, the modification time is the recency, and the
  title is the last `custom-title` (preferred) or `ai-title` found in the
  transcript's tail. A missing or unreadable store yields the empty state, never
  an error. Alternatives: `~/.claude.json` (rejected — it holds duplicate keys
  that differ only in case and does not reliably list per-project sessions) and
  scanning whole transcripts (rejected — a transcript can be hundreds of MB).
- **D3 — Read only the transcript tail for the title.** A transcript can be very
  large, so only the last ~64 KB is read, decoded lossily, and a partial leading
  line (when the read starts mid-file) is dropped. A file with no title line
  yields an empty name, which the selector renders as the short id.
- **D4 — Send with `claude --bg --resume` and reuse the CLI resolver.** The
  message is one positional argument after the fixed flags, addressed by the
  full session UUID; `--bg` returns once the message is accepted. The native
  resolver and no-window spawn already exist for Claude Code in
  `claude_connect.rs` and are reused (`resolve_cli` widened to `pub(super)`).
- **D5 — Reuse the send-only outcome vocabulary.** The three outcomes (queued,
  not queued with a reason, unknown) and the bounded wait are the same shape as
  the Codex path's; only the capability probe differs — Claude Code has no
  subcommand to probe, so the send runs directly and maps a spawn failure to
  "CLI unavailable", a non-zero exit to "rejected" and a timeout or absent exit
  code to unknown. No fallback, replay or raw output.
- **D6 — Skills and search follow the selected agent.** A skill is offered only
  when `registrations[id].claudeCodeIntact` (Claude Code) or `codexIntact`
  (Codex) is true. A Codex button sends `$<id>`; a Claude Code button sends
  `/<skill-name>`, where `<skill-name>` is the skill id — the form Claude Code
  resolves against its installed skills. The input search uses `/` for Codex and
  `@` for Claude Code, so the search prefix never equals the invocation prefix
  it fills in.
- **D7 — Remember the target per agent.** The remembered target records the
  agent, the home and the full session id; it is restored only on an exact match
  for the current agent, mirroring the Codex bar's D6.
- **D8 — Regenerate bindings.** The new commands are `#[tauri::command]
  #[specta::specta]`, so `bun run bindings:generate` must run in `handy_core/`.
- **D9 — Report and block an agent whose CLI is not installed.** Each session
  list carries a `cliInstalled` flag computed from the same resolver its send
  path uses (`resolve_native_codex` for Codex, the shared `resolve_cli` for
  Claude Code), so the notice matches what a send would report as "CLI
  unavailable". When the flag is false the bar shows a notice naming that agent
  and disables its send action, skill buttons and target selector, while the
  agent switch stays available so the user can reach an installed agent. The
  command input stays editable so the command can be copied instead (D11). The
  flag rides on the existing mount load, so no extra
  command or round trip is added. Alternatives: a separate install-probe command
  (rejected — a second round trip for a value the list already carries) and
  relying on the send-time outcome alone (rejected — the user would type a
  message and only then learn the CLI is missing).
- **D10 — Group the target list by project, headed by the project name.** Each
  session carries the last segment of its working directory as `project`: for
  Codex the catalogue's `cwd` column (already read for the local-thread filter),
  and for Claude Code the `cwd` recorded on every transcript line — both parsed
  with the same `last_path_segment` helper, so the two agents group alike. The
  selector renders one labelled section per project, sections ordered by their
  most recent session and sessions keeping their recency order inside a section;
  a session whose directory is unknown forms a headless section. The project
  name is the directory's last segment (not the full path), which is what the
  user recognizes and stays short in the popup. Alternatives: the encoded Claude
  `projects/<slug>` directory name (rejected — a slug replaces separators with
  `-`, so a hyphentated folder name is ambiguous), a second nested control
  (rejected — the popup is already a list; a heading is enough), and no grouping
  (rejected — a long cross-project list is hard to scan).
- **D11 — The send action delivers, or copies when it cannot; Enter submits.**
  The send button and the Enter key share one action: it delivers when the bar
  can, and otherwise copies the command to the system clipboard and tells the
  user to paste it into the agent themselves. Every reason a send would fail
  converges on this one fallback — an agent whose CLI is not installed, no target
  session, or a send the CLI rejected or left unknown — so a dead end becomes the
  useful next step. In copy mode the action presents itself as Copy (label and
  icon), so it is never misrepresented as a send. This supersedes the input block
  in D9: the command input stays editable so a command can be written and copied.
  Copy is the WebView's `navigator.clipboard`, the app's existing copy path (see
  `CopyContextMenu`), so no backend command is added. Alternatives: a separate
  copy button (rejected — a second control for the same text) and keeping the
  input disabled on a missing CLI (rejected — it would block the copy path too).
- **D12 — The bar offers only the agents the skill install supports, and
  WorkBuddy is copy-only.** The dropdown lists Codex, Claude Code and WorkBuddy —
  exactly the agents the skill install supports as targets (see `SkillPicker`'s
  `Target`), so the bar never offers an agent with nowhere to install skills. An
  earlier "Other agent" choice was dropped: it named no real agent, so no skill
  install backed it. WorkBuddy installs skills (a store under `~/.workbuddy/skills`
  and a `workbuddyIntact` registration) but exposes no session list and no send
  command, so it is copy-only: the bar shows the skills installed for WorkBuddy,
  hides the target selector, and every action — a skill button or the send action
  — copies the command instead of delivering it (D11). An `ADDRESSABLE` table
  marks which agents expose a session list and a send command, so one render path
  serves a deliverable agent and a copy-only one. Alternatives: listing every
  known CLI, including ones with no skill install (rejected — the bar should match
  the skill-install targets), and a per-agent send stub for WorkBuddy (rejected —
  no session or send API exists to wire up yet).

## Risks / Trade-offs

- [Claude Code's session layout is an internal format and may change] → Keep the
  path, the file name, the recency and the title extraction in one module;
  degrade to the empty state on any failure; never block the rest of the app.
- [A transcript is huge] → Read only the tail; a missing title is cosmetic and
  falls back to the short id.
- [A session id repeats across projects] → Match on the full id within one home;
  show the short id when the title is unavailable.
- [The CLI has no `queue` subcommand to probe] → Map a spawn failure to "CLI
  unavailable" and a non-zero exit to "rejected"; a stale CLI therefore reports
  "rejected" rather than "unsupported", which the guidance text covers.

## Migration Plan

No data migration. The Codex path is unchanged; a user who never selects Claude
Code sees the bar behave exactly as before. The remembered Codex target keeps
restoring and the remembered agent defaults to Codex.

## Open Questions

- Whether a very old Claude Code without `--bg` should be reported as
  "unsupported" rather than "rejected" is cosmetic and can be settled in
  qualification.
