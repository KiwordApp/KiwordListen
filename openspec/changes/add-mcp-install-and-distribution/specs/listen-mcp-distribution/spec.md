# Spec Delta

## Purpose

Packages the Kiword Listen MCP server for one-command installation and discovery through npm, the Official MCP Registry, and the Windows Package Manager (winget), so users and AI agents always resolve the latest stable release.

## ADDED Requirements

### Requirement: npm package ships a standalone MCP server

The project SHALL publish an npm package `@kiwordapp/listen-mcp` that starts the MCP server over stdio without requiring the desktop app to be installed first, and SHALL forward extra CLI arguments such as `--db <path>` to the server.

#### Scenario: Run with the desktop app installed

- **WHEN** a client runs `npx -y @kiwordapp/listen-mcp@latest`
- **THEN** the server starts over stdio and reads `listen.db` from the standard per-user app data directory

#### Scenario: Run before the desktop app is installed

- **WHEN** a client runs `npx -y @kiwordapp/listen-mcp@latest` on a machine without Kiword Listen
- **THEN** the MCP server still completes the handshake and `get_app_status` reports `app_missing`

#### Scenario: Unsupported platform

- **WHEN** the package runs on a platform with no bundled server binary
- **THEN** it exits with a clear error listing the supported platforms and the product download link

### Requirement: Official MCP Registry listing verifies package ownership

The project SHALL publish a `server.json` entry to the Official MCP Registry whose `name` equals the `mcpName` in the npm package, points at the npm package with `registryType: npm` and `transport.type: stdio`, and records the same version as the npm release.

#### Scenario: Publish after npm release

- **WHEN** a stable release publishes the npm package and then runs `mcp-publisher publish`
- **THEN** registry validation succeeds because `mcpName` matches `server.json.name`

#### Scenario: Version mismatch is rejected

- **WHEN** `server.json` names a version that does not exist in the npm package
- **THEN** the registry publish fails and the release job reports the error

### Requirement: Registry metadata tracks every stable release

Each stable release SHALL republish the registry entry with the new version so the registry's latest entry matches the npm `latest` dist-tag, and the published install command SHALL use `@latest` rather than a pinned version.

#### Scenario: New release reaches registry clients

- **WHEN** a new stable version is published to npm and the registry entry is updated
- **THEN** the registry lists the new version as latest and clients launching `npx -y @kiwordapp/listen-mcp@latest` resolve it on their next MCP process start

#### Scenario: Prerelease stays out of the registry

- **WHEN** a release candidate is published
- **THEN** the registry entry and install documentation continue to point at the latest stable version

### Requirement: winget manifest makes installation a single command

The project SHALL provide a winget manifest for package id `Kiword.Listen` that installs the signed NSIS installer from the stable GitHub release, so `winget install --id Kiword.Listen -e` installs the latest stable app.

#### Scenario: Fresh machine installs with one command

- **WHEN** a user runs `winget install --id Kiword.Listen -e` on Windows
- **THEN** winget downloads the latest stable NSIS installer, verifies its hash, and installs Kiword Listen

#### Scenario: Release candidate is not submitted to winget

- **WHEN** only a prerelease exists for a version
- **THEN** no winget manifest is submitted for that version

### Requirement: Install instructions agree across surfaces

The MCP server instructions, `get_app_status` result, README, and release documentation SHALL use the same product site, download link, repository link, and winget command.

#### Scenario: Agent and README show the same install paths

- **WHEN** a user compares the links returned by `get_app_status` with the README installation section
- **THEN** the product site URL, latest release URL, repository URL, and winget command are identical
