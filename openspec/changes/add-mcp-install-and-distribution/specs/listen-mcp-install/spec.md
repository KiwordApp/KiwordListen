# Spec Delta

## Purpose

Lets an AI agent connected to the Kiword Listen MCP server detect that the desktop app or its database is missing and guide or perform the installation without the MCP connection failing.

## ADDED Requirements

### Requirement: MCP server starts without the desktop app

The MCP server SHALL complete the protocol handshake even when the desktop app or `listen.db` is missing, so a connected agent can receive install guidance instead of a connection failure.

#### Scenario: Handshake without listen.db

- **WHEN** an MCP client launches the server and no `listen.db` exists
- **THEN** initialization succeeds and the tools list is available

#### Scenario: Instructions name the install prerequisite

- **WHEN** the client receives the server instructions during initialization
- **THEN** the instructions state that the Kiword Listen desktop app is required, include the download links, and tell the agent to call `get_app_status` instead of retrying failing queries

### Requirement: Missing-app tool errors carry structured install guidance

The MCP server SHALL return a structured error for data tools when `listen.db` is missing, identifying the current installation state and giving the exact next action, and SHALL never return an empty result or hang.

#### Scenario: App is not installed

- **WHEN** a data tool such as `list_meetings` is called and the app executable is absent
- **THEN** the error reports `state: app_missing` with the winget command, the product site, and the GitHub releases download link

#### Scenario: App installed but never launched

- **WHEN** a data tool is called, the app executable exists, and `listen.db` does not
- **THEN** the error reports `state: db_missing` and tells the user to open Kiword Listen once so it creates its data

#### Scenario: Database needs a clean upgrade

- **WHEN** a data tool is called against a `listen.db` missing a required schema column
- **THEN** the error reports `state: schema_old` with the existing clean-upgrade guidance

### Requirement: get_app_status reports installation state and install paths

The MCP server SHALL expose a read-only `get_app_status` tool that returns the current state as one of `ready`, `app_missing`, `db_missing`, or `schema_old`, together with the install command and download links.

#### Scenario: Ready state

- **WHEN** the app binary and a compatible `listen.db` are present
- **THEN** `get_app_status` returns `state: ready` and no install action is required

#### Scenario: Agent receives copy-ready install options

- **WHEN** `get_app_status` reports a state other than `ready`
- **THEN** the result includes `installCommand` (`winget install --id Kiword.Listen -e`), `downloadUrl` (`https://github.com/KiwordApp/KiwordListen/releases/latest`), `websiteUrl` (`https://www.kiword.app/listen`), and `repositoryUrl` (`https://github.com/KiwordApp/KiwordListen`)

### Requirement: Agent-callable install_listen tool

The MCP server SHALL expose an `install_listen` tool that starts installation only when invoked through a tool call, attempts winget when available, and falls back to opening the download page when winget is unavailable or fails.

#### Scenario: Winget install succeeds

- **WHEN** the agent invokes `install_listen` and winget is available on Windows
- **THEN** the server runs `winget install --id Kiword.Listen -e --accept-package-agreements --accept-source-agreements`, waits for it to finish, and returns success with the next step to open Kiword Listen once

#### Scenario: Winget unavailable or fails

- **WHEN** `install_listen` is invoked and winget is missing, not permitted, or returns an error
- **THEN** the tool opens `https://www.kiword.app/listen` in the default browser and returns a fallback result with the manual download link

#### Scenario: No installation side effect outside the tool

- **WHEN** the server starts, completes initialization, or serves read tools
- **THEN** it does not open a browser, run winget, or install anything on its own

#### Scenario: User declines the tool call

- **WHEN** the MCP client denies approval for `install_listen`
- **THEN** nothing is installed or opened, and the agent can still share the links from `get_app_status`

### Requirement: Installed app is usable without reconnecting

After the user installs Kiword Listen and launches it once, the existing MCP server process SHALL serve data tools on the same connection without requiring a client restart or reconnect.

#### Scenario: Retry after installation

- **WHEN** a data tool failed with `app_missing` or `db_missing`, the user installed and launched Kiword Listen, and the agent calls the tool again
- **THEN** the tool succeeds without restarting the MCP server or the client
