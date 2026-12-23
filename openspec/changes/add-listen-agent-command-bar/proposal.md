# Proposal

## Why

An installed Listen skill only pays off once its instruction actually reaches a running agent session. Today the user must open the Skills library, find the skill, copy its prompt, switch to the agent, and paste it — and most users cannot recall the exact wording to type it themselves. Home is the surface a session already starts from, so a command bar there removes that detour. Delivery is one-way: the user only needs the command to land in the session, so no reply path is needed.

## What Changes

- Add a command bar to the Home page: a target-session selector, one-click buttons for the user's installed skills, a free-text input, and a send action.
- The first Beta targets packaged Listen on Windows and an existing local Codex Desktop conversation, using a verified Codex CLI to queue text by full thread ID. The catalogue identifies candidates, not live windows.
- Discover the user's Codex sessions by reading Codex's local thread catalogue under the Codex home and listing each locally resumable session's id, title, and last-updated time, newest first.
- A skill button sends that skill's `$<id>` invocation, which Codex resolves against the skills it already has installed, rather than pasting the skill body.
- Distinguish queue acceptance, confirmed non-delivery and an unknown outcome. Never claim execution, read replies or automatically retry.
- Keep the selected target visible. Restore the previous target only when its exact identity still matches; never substitute a different conversation.
- Qualify the packaged route before building the full toolbar. Publish verified Skill support only after confirming on real hardware that `codex queue` resolves the `$<id>` invocation to an installed skill.
- Relay only content the user explicitly clicks or types; transcript text is never sent as a command on its own.
- **Out of scope:** Claude Code and Antigravity adapters (deferred to a follow-up change), any receive/echo-back path, MCP-based delivery, and launching agent sessions from the app.

## Capabilities

### New Capabilities

- `listen-agent-command-bar`: The Home command bar that lists a user's agent sessions and relays user-initiated skill instructions and free-text commands into an existing session, starting with Codex.

### Modified Capabilities

None.

## Impact

- Backend (`handy_core/src-tauri/src/listen/`): a new module for Codex session discovery and message queuing, exposing Tauri commands; `bindings.ts` regenerated.
- Frontend (`src/listen/features/`): a new Home command-bar component wired into `HomeModule`, reusing the existing skill catalog store to list installed skills and build their `$<id>` invocations.
- i18n: new keys under `listen.agentBar.*` added to every locale.
- No change to existing MCP tools, skill install flows, or the recording pipeline.
