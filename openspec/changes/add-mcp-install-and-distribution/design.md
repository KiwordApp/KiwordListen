# Design

## Context

The standalone MCP server in `server/` already resolves `listen.db` lazily per tool call (`open_db`), so the handshake does not depend on the database, and `get_info` already carries server instructions. It opens the database read-write with a busy timeout and tolerates older schemas through a temporary view. The desktop app ships as a signed NSIS installer built by the Release workflow, which also writes `latest.json` for the in-app updater.

## Goals / Non-Goals

**Goals:**

- Let an agent discover the missing app, present one-command install paths, and trigger installation on the user's behalf.
- Make `npx -y @kiwordapp/listen-mcp@latest` and `winget install --id Kiword.Listen -e` the two supported install entry points.
- Publish and keep current the Official MCP Registry entry on every stable release.

**Non-Goals:**

- No sub-agent, no macOS/Linux app installer yet (the tool falls back to the download page there).
- No silent downloading and execution of an installer from an arbitrary URL.
- No change to existing data tools, the database schema, or the app-bundled one-click setup that writes the sibling exe path into Claude Desktop/Code configs.

## Decisions

### Detection states and precedence

`get_app_status` and `open_db` share one detector returning `app_missing`, `db_missing`, `schema_old`, or `ready`:

- When the resolved `listen.db` does not exist: `app_missing` if no `Listen.exe` / `kiword-listen-mcp-server.exe` is found under `%LOCALAPPDATA%\Listen` (overridable with `KIWORD_LISTEN_APP_DIR` for tests and portable installs), otherwise `db_missing`.
- When `listen.db` exists: `schema_old` if `people` lacks `is_system` (the previous `open_db` guard), otherwise `ready`. An existing compatible database stays usable even when the default install folder is absent, so portable installs that pass `--db` keep working and tests with temp databases stay independent of a locally installed app.

The detector lives next to `resolve_db_path` so the standard paths stay in one module. The server keeps the app directory next to `db_path` so tests can inject it without process-global environment state.

### Structured guidance instead of plain errors

A missing database currently returns a free-form `McpError` string. Change the message to compact JSON with `state`, `message`, `installCommand`, `downloadUrl`, `websiteUrl`, and `repositoryUrl`; MCP clients forward tool error text to the model, so the model can quote exact commands and links. `get_app_status` returns the same object as normal tool output. Add one paragraph to the `initialize` instructions naming the prerequisite and telling the agent to call `get_app_status` first when a data tool reports `app_missing` or `db_missing`. The server remains stdout-clean: diagnostics stay on stderr.

### `install_listen` runs detached and returns immediately

A synchronous `winget install` can take minutes and exceed client tool timeouts, and the install needs a UAC prompt. `install_listen` therefore:

1. On Windows with winget on `PATH`, spawn `winget install --id Kiword.Listen -e --accept-package-agreements --accept-source-agreements` hidden and detached, then return `{ started: true, via: "winget", nextSteps }`.
2. Otherwise (missing winget, non-Windows, or `method: "download"`), open `https://www.kiword.app/listen` in the default browser and return the same shape with `via: "download-page"` plus the direct download URL.

The tool never runs at startup or during read tools; it only acts on an explicit tool call, which the client gates with its normal approval prompt. The returned `nextSteps` tell the user to open Kiword Listen once after installation; the lazy `open_db` makes the next data-tool call succeed on the same connection with no reconnect.

### npm layout: wrapper plus platform packages

Add a `packages/` workspace directory with:

- `@kiwordapp/listen-mcp` — thin launcher (`bin/cli.js`): resolves the platform package through `optionalDependencies`, spawns its server binary with inherited stdio, forwards all arguments (`--db`, etc.), and exits with a clear unsupported-platform message when no binary is installed.
- `@kiwordapp/listen-mcp-win32-x64` — holds `kiword-listen-mcp-server.exe`, marked `os: ["win32"], cpu: ["x64"]`.

Bundling the server binary in the platform package (rather than expecting the app-bundled exe) is what keeps the server launchable before the app is installed; it also decouples MCP server releases from app releases and lets `@latest` update the server independently. The wrapper defines `mcpName: "io.github.KiwordApp/kiword-listen"` to satisfy registry ownership verification.

### Namespace choice: GitHub org auth

Publish under `io.github.KiwordApp/kiword-listen` using the Release workflow's GitHub OIDC token (`id-token: write`, no stored secret) and a pinned `mcp-publisher` release verified by its Sigstore bundle. A domain namespace (`app.kiword/listen`) would require an Ed25519 DNS TXT record and a stored private key; it can be adopted later without changing the npm package, only `server.json.name` and `mcpName`.

### Registry and winget release integration

The Release workflow gains a post-publish job gated on stable releases (`prerelease=false`) that:

1. Verifies `server/Cargo.toml`, npm package versions, and `server.json` agree.
2. Publishes the platform package, then the wrapper package, polls npm until both resolve.
3. Runs `mcp-publisher publish`, then reads back the registry entry to confirm the version.
4. Prints the winget manifest inputs (version, installer asset URL, SHA256) from the published release.

Winget submission stays human-in-the-loop because it targets `microsoft/winget-pkgs`: keep manifest templates under `packaging/winget/` and a procedure in `RELEASING.md` using `wingetcreate update Kiword.Listen --version ... --urls ... --submit` (or a manual PR). The user assists with the PR; release candidates are never submitted.

## Risks / Trade-offs

- [Installer asset name or hash changes] → the winget manifest derives the URL and SHA256 from the published release; the docs procedure has a manual verification step before submitting the PR.
- [npm scope does not exist or lacks publish rights] → create the `@kiwordapp` npm organization and a release token with 2FA-bypass before the first release; the workflow fails fast on publish errors.
- [MCP clients without Node cannot run npx] → keep the app's one-click connect writing the direct sibling exe path; document winget and manual download as alternatives.
- [Detached winget fails silently (UAC declined, source error)] → the tool returns "started", not "installed"; the agent re-checks `get_app_status` and falls back to the download page when state stays `app_missing`.
- [Registry preview changes] → `server.json` uses the pinned schema URL and `mcp-publisher` version; a schema bump is a one-line update.
- [Newer npm server opens an older app database] → existing schema guard and temporary view stay in place; old schemas still return `schema_old` rather than corrupting data.
