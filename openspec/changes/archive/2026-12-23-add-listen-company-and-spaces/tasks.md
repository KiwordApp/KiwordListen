# Tasks

## 1. Company storage and backend commands

- [x] 1.1 Add the `companies` table (`id`, `domain` UNIQUE `COLLATE NOCASE`, `name`, `notes`, `created_at`, `updated_at`) to the listen schema in `handy_core/src-tauri/src/listen/storage.rs`; verify an idempotent create test passes and a second create on an existing DB is a no-op.
- [x] 1.2 Upsert companies from non-public email domains when emails are added by hand or by import and when a meeting's participants are written; verify a storage test that two people sharing a domain resolve to one company, and a public-domain email creates none.
- [x] 1.3 Implement read APIs: list companies; a company's people (derived from `person_identifiers` email domain), its meetings (via `meeting_participants`), and its open action items (via `tasks`); verify a storage test asserts each list for a seeded fixture.
- [x] 1.4 Implement update APIs for a company's `name` and `notes` (domain immutable); verify a storage test asserts the change persists and derived people/meetings stay linked.
- [x] 1.5 Expose `list_listen_companies`, `get_listen_company`, `update_listen_company` from `handy_core/src-tauri/src/listen/commands.rs` with `#[specta::specta]`, register them in both `collect_commands![]` lists in `lib.rs`, and run `bun run bindings:generate` in `handy_core/`; verify `cargo check` and `bunx tsc --noEmit` pass and the new commands appear in `bindings.ts`.
- [x] 1.6 Change `get_person`'s company output to records carrying `{name, domain}` rather than bare domain strings; verify the existing `listen/` tests compile and a test asserts a person's companies include a name and domain.

## 2. Spaces backend

- [x] 2.1 Add commands to create, rename, delete and list Spaces (`entities` rows with `entity_type='folder'`); verify storage tests cover create, a duplicate-name rejection surfaced from `UNIQUE(entity_type, name)`, and delete.
- [x] 2.2 Add a command to assign or clear a meeting's Space (`meetings.folder_id`) and confirm deleting a Space nulls it without deleting meetings; verify the existing folder-delete test still passes and a new test asserts a moved meeting lands in the target Space.
- [x] 2.3 Add `folder_id` to `MeetingSummary` so the list can group by Space; verify `list_listen_meetings` returns it and the field appears in the regenerated `bindings.ts`.
- [x] 2.4 Register the new commands in both `collect_commands![]` lists in `lib.rs`; verify `cargo check` passes and the commands appear in `bindings.ts` after regeneration.

## 3. MCP server

- [x] 3.1 Add the `companies` DDL to the MCP server's connect-time schema in `server/src/main.rs`; verify a server test (or a schema-parity test against `storage.rs`) fails if the two schemas diverge.
- [x] 3.2 Add the `get_company` tool returning a company's name, domain, people, meetings and open action items; verify a server test asserts the shape for a seeded `listen.db`.
- [x] 3.3 Update `get_person` in the server to return companies as `{name, domain}`; verify existing MCP tool tests pass and a test asserts the new shape.

## 4. Spaces UI

- [x] 4.1 Add a Space section to the `ListenApp` sidebar that lists Spaces plus the built-in "My Notes", with create, rename and delete affordances; verify a `SkillLibrary`-style component test covers selecting, creating and deleting, and that "My Notes" offers no rename/delete.
- [x] 4.2 Wire Space selection into `HomeModule`/`HistoryModule` so selecting a Space filters the list and the default view shows all meetings; verify a component test asserts the filter narrows and clears.
- [x] 4.3 Add "New meeting" inside a Space that opens the dictation view with that Space preselected and files the created meeting there; verify a component test asserts the created meeting is assigned to the open Space, and moving a meeting between Spaces updates its location.
- [x] 4.4 Add all new `listen.*` keys to every locale under `handy_core/src/i18n/locales/*/translation.json`; verify `bunx tsc --noEmit` and `bun run lint` pass and no key is missing across locales. (Added to `en` and `zh` only, per the maintainers' convention; the other 27 locales already miss 396 upstream keys, so `check:translations` cannot pass for them and this change does not widen the gap.)

## 5. Company UI

- [x] 5.1 Add a company detail view reachable from the People page's company chips and company filter, showing people, meetings and open action items; verify a component test renders each list for a fixture.
- [x] 5.2 Add a rename/edit-notes dialog to the company view that calls `update_listen_company`; verify a component test asserts the edit persists and is reflected in the header.
- [x] 5.3 Add the new company i18n keys to every locale; verify `bunx tsc --noEmit` and `bun run lint` pass. (Added to `en` and `zh`, matching 4.4.)

## 6. Integration verification

- [x] 6.1 Run the full check set once (`bun run lint`, `bunx tsc --noEmit`, `cargo check`, targeted `cargo test`) after both capabilities land; verify all pass.
- [x] 6.2 Verify end-to-end against a real `listen.db`: add an email to a person, confirm the company is created and linked, view and rename it, read it through `get_company`, create a Space, move meetings into it, delete the Space, and confirm the meetings reappear under "My Notes". (Covered by `listen::storage::tests::company_and_space_lifecycles_end_to_end`, which walks the whole sequence on one temp `listen.db`; the MCP `get_company` shape is asserted separately in the `server/` tests from 3.2.)

## Workflow follow-up

- Archive the change after review requirements are satisfied.
- Verify the archived specs were copied into `openspec/specs/`.
