# Design

## Context

See proposal.md - Why. Existing building blocks this design reuses:

- `entities(entity_type IN ('folder','person','company'))` and `meetings.folder_id`
  already exist; `folder` is the only type in use (person/company rows are legacy), and a
  test already proves deleting a folder nulls `meetings.folder_id` without cascading. There
  are, however, no commands or UI to create, rename, delete or list folders, and History has
  no folder filter.
- People carry emails as `person_identifiers(kind='email')`, and a `person_companies` VIEW
  already derives a company as `lower(domain)` for every non-public email domain (public
  domains live in `public_mail_domains`). It is read-only: there is no company record to
  rename or annotate.
- The MCP server (`server/src/main.rs`) opens the same `listen.db` with a busy timeout,
  creates its own copy of the schema on connect, and exposes `get_person` (which returns
  companies as bare domain strings). There is no `get_company`.
- The Kiword shell (`src/listen/ui/ListenApp.tsx`) owns a `w-56` sidebar built from a
  `NAV_ITEMS` array (home / people / skills / settings); Home (`HomeModule`) owns both the
  finished-session list (`HistoryModule`) and the dictation view. `MeetingSummary` does not
  currently carry `folder_id`; `MeetingDetail` does.

## Goals / Non-Goals

**Goals:** a first-class, editable company keyed by email domain with automatic
derivation and agent access; a Space (folder) organization surfaced end-to-end.

**Non-Goals:** changing note/transcript/attachment storage; cross-device sync or sharing;
manual person→company assignment when no matching email exists; converting the legacy
`entities` company/person rows.

## Decisions

- **Company is its own table, not the legacy `entities` type.** Add
  `companies(id, domain UNIQUE COLLATE NOCASE, name, notes, created_at, updated_at)`.
  Rationale: `entities` keys on `(entity_type, name)` and its company/person types are
  documented legacy; people were deliberately made independent of `entities` for foreign-key
  integrity. A dedicated table keeps identity clean and metadata editable. Alternative kept
  the `person_companies` VIEW only (rejected: not editable, no stable id) or reused `entities`
  (rejected: name-keyed, collides with folder semantics).
- **Membership stays derived.** A person's companies remain the set of `companies` whose
  `domain` matches one of that person's email domains; a company's people/meetings/items are
  derived by joining `person_identifiers` → `companies` → `meeting_participants`/`tasks`. The
  table stores identity and optional edits only (store least, derive most). No manual
  person→company link table is introduced.
- **Companies are upserted, never garbage-collected.** Missing domains are created when an
  email is added and when meetings are processed; removing an email unlinks the person but
  leaves the company record. Rationale: a renamed/annotated company must survive identifier
  churn. Alternative: recreating companies on demand (rejected: loses edits).
- **Spaces reuse `entities(entity_type='folder')` + `meetings.folder_id`.** No new storage.
  "My Notes" is the NULL folder, represented only in the UI, not as a stored row — so it can
  never be deleted or renamed and existing unfiled meetings need no migration. Alternatives:
  a `spaces` table (rejected: duplicates existing support) or a real "My Notes" entity
  (rejected: deletable/renamable, and would force a backfill).
- **`MeetingSummary` gains `folder_id`** so the list can group/filter without a second
  lookup; `list_meetings` in the MCP server keeps its existing folder filter.
- **MCP additions:** a `get_company` tool mirroring `get_person`; `get_person`'s companies
  become `{name, domain}` records. The server's connect-time schema must include `companies`
  so it can read companies even before the app has created the table.
- **UI placement:** the Space list is a new sidebar section in `ListenApp` (Home stays the
  "all meetings" view; selecting a Space filters `HistoryModule`); a company detail/edit view
  is reached from the People page's company chips and its company filter, reusing the
  existing immersive-detail pattern.

## Risks / Trade-offs

- [Two schema copies drift (app `storage.rs` vs MCP server)] → keep the `companies` DDL and
  the email→domain derivation in one place per crate and add a test that both schemas create
  the table.
- [Email-domain mapping is coarse: contractors, personal domains, one domain for many
  sub-brands] → companies are grouping/display only; renaming is non-destructive and no
  automatic merges are performed, so a wrong grouping is editable, not corrupting.
- [Persistence of companies appears to contradict "derive most"] → the table holds only
  identity + user edits; all membership is derived, so the stored surface stays small.
- [`entities` UNIQUE(entity_type, name) blocks two Spaces with the same name] → accepted and
  surfaced as a validation error on create/rename.
- [Renaming a company must not break derivation] → the domain is immutable and never edited;
  only `name`/`notes` change.

## Migration Plan

Additive only: `CREATE TABLE IF NOT EXISTS companies` on both schemas; no backfill and no
data migration. Existing meetings stay unfiled and appear under "My Notes". Rollback is
dropping the table and the new commands; no existing data is altered.

## Open Questions

- Whether the companies list should live inside the People page or gain its own sidebar
  entry; this affects presentation only, not the specs or the task breakdown.
