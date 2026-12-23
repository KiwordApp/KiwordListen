# Tasks

## 1. Person identity and name resolution

- [x] 1.1 Update the baseline schema so `people.name` and name identifiers may repeat while email and other strong identifiers remain unique; add an incompatible-schema check with an actionable clean-upgrade error, and verify tests cover duplicate names, unique emails, and rejection of an old database.
- [x] 1.2 Replace single-result name lookup with zero/one/many resolution across current names and aliases; verify unique names resolve, duplicate names return all candidate IDs, and ambiguous roster ingestion neither binds nor creates an extra person.
- [x] 1.3 Add an explicit create-person storage/Tauri path and allow rename-by-ID to reuse another person's name; verify storage tests prove IDs remain distinct and stable through rename.
- [x] 1.4 Ensure manual speaker assignment and person merge operations use selected IDs without resolving them back through names; run `bun run bindings:generate` in `handy_core/` and verify the generated bindings expose the ID-based commands.
- [x] 1.5 Replace name-based unknown-speaker initialization and exclude the system record from ordinary lookup/selection. Test first open, reopen with the same system ID, and ordinary create/lookup using the system label without claiming that ID.
- [x] 1.6 Test ambiguous UIA evidence with no stronger evidence (no binding or revoke a UIA-only binding), with a matching voice profile (immediate ID-based binding), and after a manual choice (unchanged).

## 2. People and speaker-assignment UI

- [x] 2.1 Update People creation and rename flows so users can confirm creation of a separate same-name person; show company/email context for duplicate entries and person ID when no context exists, add `en` and `zh` strings, and verify a component test creates and opens two separate Kevins.
- [x] 2.2 Update speaker assignment to retain the selected person ID and show disambiguating context in candidate choices; verify a component test assigns a transcript cluster to the selected Kevin when another Kevin is present.

## 3. MCP person references

- [x] 3.1 Add `search_people` results with `personId`, name, and available company/email context; update ambiguous name errors to list candidates while preserving numeric-ID `get_person` behavior, and verify MCP tests cover lookup, ambiguity, exact-ID retrieval, and stale-ID errors.
- [x] 3.2 Accept IDs and existing strings for `assignee`, `requester`, and each `assignees[]` entry. Use a typed assignee identity in the row key. Verify two same-name assignees retain separate task IDs after reordered writes and rename, and that an absent ID rejects the full write without partial changes.
- [x] 3.3 Persist and expose unresolved `requester_text` alongside `assignee_text` in the schema, task view and MCP task reads. Test round trips for both ambiguous roles (original text, no person or cluster) and both selected roles (exact IDs).
- [x] 3.4 Keep the standalone MCP schema aligned with the app schema and verify the schema-parity test plus MCP crate tests pass.

## 4. Clean-upgrade communication and integration

- [x] 4.1 Document backup/reset steps for `listen.db` and `listen_audio`, data not migrated (meetings, people, voice profiles, recordings), and the need to discard cached IDs and search again. Test two fresh databases reusing a numeric ID for different people: the same number resolves locally; only an absent ID errors.
- [x] 4.2 Run the targeted integration checks: `cargo test -p handy --lib listen`, `cargo test --manifest-path server/Cargo.toml`, `bunx tsc --noEmit` and `bun run lint` from `handy_core/`, focused People/speaker component tests from the repository root, and `openspec validate --strict`; confirm all pass.
