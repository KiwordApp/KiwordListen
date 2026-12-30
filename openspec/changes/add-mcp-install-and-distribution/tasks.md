# Tasks

## 1. MCP server detection and onboarding tools

- [x] 1.1 Add one install-state detector and shared link/command constants in `server/src/main.rs` (`app_missing` > `db_missing` > `schema_old` > `ready`, app dir overridable by `KIWORD_LISTEN_APP_DIR`); unit tests cover all four states.
- [x] 1.2 Replace the missing-DB error with the structured JSON guidance and add the install prerequisite paragraph to `initialize` instructions; unit tests assert both contain the state and links, and existing `cargo test` in `server/` stays green.
- [x] 1.3 Add the read-only `get_app_status` tool returning state plus `installCommand`, `downloadUrl`, `websiteUrl`, `repositoryUrl`; unit tests assert the ready and non-ready result shapes.
- [x] 1.4 Add the `install_listen` tool: detached winget spawn on Windows when available, browser fallback to the product site otherwise or with `method: "download"`, immediate `{ started, via, nextSteps }` result; unit tests cover winget-detected, winget-missing, and non-Windows paths without executing installers.
- [x] 1.5 Update the README MCP tool list and server instructions for the two new tools; verify with `cargo check` and `cargo test` in `server/`.

## 2. npm package and Official MCP Registry

- [x] 2.1 Create `packages/` with `@kiwordapp/listen-mcp` (launcher bin, `mcpName`, `optionalDependencies`) and `@kiwordapp/listen-mcp-win32-x64` (server exe, `os`/`cpu`); verify launcher argument forwarding and unsupported-platform exit message with a local `npm pack` smoke test.
- [x] 2.2 Add `server.json` (schema 2025-12-11, npm stdio package, version synced with `server/Cargo.toml`) and a version-sync check; verify the check passes and fails on a deliberate mismatch, and `mcp-publisher validate` accepts the file.
- [x] 2.3 Add the Release workflow registry job (stable releases only): publish platform then wrapper package, poll npm, run pinned Sigstore-verified `mcp-publisher publish` with GitHub OIDC, read back the registry entry; verify workflow syntax and review the OIDC permission and stable-gate.
- [x] 2.4 Document registry publishing and the `@latest` client snippet in `RELEASING.md` and README; verify the documented `npx -y @kiwordapp/listen-mcp@latest` line matches `server.json` and README.

## 3. winget packaging

- [x] 3.1 Add `Kiword.Listen` manifest templates under `packaging/winget/` (version, installer with nullsoft type and SHA256 placeholder, locale metadata) derived from the Release workflow's installer asset name; verify with `winget validate --manifest` when available.
- [x] 3.2 Document the stable-only winget submission and update procedure in `RELEASING.md` (wingetcreate command with release URL and SHA256, manual PR fallback); verify the commands match the template fields.
- [ ] 3.3 User-assisted initial submission PR to `microsoft/winget-pkgs`; verify `winget install --id Kiword.Listen -e` installs the latest stable build on a clean Windows machine.

## 4. Integration verification

- [ ] 4.1 End-to-end on a machine without Kiword Listen installed: run `npx -y @kiwordapp/listen-mcp@latest`, confirm handshake, `get_app_status` returns `app_missing`, and `install_listen` starts winget or opens the product site.
- [x] 4.2 After installing and launching Kiword Listen once, call a data tool on the same MCP connection and confirm it succeeds without reconnecting.
- [x] 4.3 Confirm the product site, latest release, repository links, and winget command are identical across README, server instructions, and `get_app_status` output.

## Workflow follow-up

- Archive the change after review and verification are complete.
