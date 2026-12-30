# Proposal

## Why

Users who connect the Kiword Listen MCP server before installing the desktop app get a generic `listen.db not found` error and no path to install. Distribution also requires downloading an installer by hand, so neither the AI agent nor the user gets a one-command install or an installable surface in the Official MCP Registry and winget.

## What Changes

- Add MCP onboarding tools so an AI agent can inspect installation state and install Kiword Listen on the user's behalf: `get_app_status` (returns `ready` / `app_missing` / `db_missing` / `schema_old` plus the download links and winget command) and `install_listen` (opens the download page, or runs `winget install Kiword.Listen -e` when winget is available and the user approves).
- Teach the MCP server to stay usable without the app: keep the handshake working, include the install prerequisite and links in `initialize` instructions, and replace the missing-DB error with structured guidance that names the state and next step.
- Centralize the user-facing download locations: product site `https://www.kiword.app/listen`, latest GitHub release `https://github.com/KiwordApp/KiwordListen/releases/latest`, repository `https://github.com/KiwordApp/KiwordListen`.
- Ship an npm wrapper `@kiwordapp/listen-mcp` that carries the standalone server binary per platform (so it connects even before the app is installed) and publish `server.json` to the Official MCP Registry under a verified `mcpName`, so clients can add the server with `npx -y @kiwordapp/listen-mcp@latest`.
- Add a winget manifest for `Kiword.Listen` (user-assisted PR to `microsoft/winget-pkgs`) so `winget install Kiword.Listen -e` is the single install command suggested by the MCP tools and docs.
- Document the registry and winget release procedure next to the existing release instructions.

## Capabilities

### New Capabilities

- `listen-mcp-install`: MCP-server-side onboarding — app/database state detection, install guidance in server instructions and tool errors, and agent-callable status and install tools.
- `listen-mcp-distribution`: npm wrapper, Official MCP Registry metadata, and winget manifest that make installation a single command and always resolve the latest released app.

### Modified Capabilities

None.

## Impact

`server/` (new tools, instructions, error text, tests), new npm wrapper package and `server.json`, `.github/workflows/release.yml` (registry publish after a stable release), README/RELEASING docs. No changes to `listen.db` schema or existing MCP tools.
