# Proposal

## Why

Listen currently treats a person's display name as unique, so two real people named Kevin cannot exist independently. Agents already receive local `personId` values, but name-based resolution and automatic attribution can still collapse same-name people instead of asking which person is intended.

## What Changes

- Allow multiple person records to share a display name while keeping each person identified by its database-local ID.
- Add a people lookup path for agents that returns candidate IDs and safe disambiguating context. Require ID-based references after a candidate has been selected.
- On ambiguous names, return candidates for identity lookup and never bind from name evidence alone. Preserve manual and voice-profile bindings. Keep the system's unknown speaker independent of display-name lookup.
- Allow ID-based single and multiple task assignments without collapsing same-name assignees; preserve ambiguous assignee and requester names as unlinked text.
- Update People and speaker-assignment UI to distinguish same-name entries and let users select the intended person.
- Use the agreed clean upgrade instead of migrating `listen.db`; disclose the local-data reset and require fresh person lookup because numeric IDs can be reused.

## Capabilities

### New Capabilities

- `listen-person-identity`: Person IDs are canonical, display names may repeat, and ambiguous name references require explicit disambiguation.

### Modified Capabilities

- `listen-speaker-attribution`: Name-only automatic attribution must not bind a speaker when the name matches multiple people.

## Impact

- Listen SQLite schema and name/alias resolution in `handy_core/src-tauri/src/listen/storage.rs` and `storage/naming.rs`.
- Tauri person commands and generated bindings; People and meeting speaker-assignment UI.
- MCP person lookup and references in `server/src/main.rs`, including an ID-bearing candidate lookup path.
- Tests for storage, speaker attribution, People UI, and MCP tools.
- Upgrade/release guidance: this clean upgrade resets the existing local Listen database; no row-by-row data migration is included.
