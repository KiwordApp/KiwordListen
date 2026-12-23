# Design

## Context

The `people` table uses an autoincrement `id` but also enforces `UNIQUE(name)`. Name and email identifiers are globally unique in `person_identifiers`. Storage helpers resolve a name to one person, roster writes create a person when no match is found, and the meeting speaker assignment UI currently sends a selected person's name to the backend. MCP already accepts numeric `PersonRef` values for `get_person` and filters, and `get_person` returns `personId`; a separate people candidate search is not available.

The Listen schema is a baseline created with `CREATE TABLE IF NOT EXISTS`, without a versioned migration path. This change follows the user's clean-upgrade decision rather than migrating existing records.

## Goals / Non-Goals

**Goals:**

- Make a local person ID the reference used for distinct person records, user selections, and agent follow-up operations.
- Allow duplicate current names and name aliases without weakening uniqueness for strong identifiers such as email.
- Ensure name-only ambiguity is visible and never silently binds to one candidate.
- Expose enough candidate context to let users and agents choose deliberately.

**Non-Goals:**

- Inferring that two same-name people are the same person, or automatically merging them based on voice, employer, or meeting context.
- Globally portable person IDs across Listen databases, machines, database resets, deletion, or merges.
- Preserving rows from the pre-change `listen.db` through an in-place schema migration.

## Decisions

### Person IDs are canonical; names and name aliases are searchable labels

Remove the unique constraint on `people.name`. Keep unique constraints for non-name identifiers, including email, while allowing name identifiers to collide. Name lookup must collect distinct person IDs from both current display names and name identifiers; it returns a person only for one match, an explicit ambiguity for multiple matches, and no match for zero.

Creating a person from the People UI is an explicit operation. If the entered display name already exists, the UI confirms that the user intends to create a separate person. A rename targets a person ID and may reuse another person's display name. Name-only automatic ingestion may create a person only when no current name or alias matches; multiple matches remain unresolved and do not create an arbitrary third person.

Initialize the unknown-speaker system row by a reserved internal identity, not `ON CONFLICT(name)` or a label lookup. Reopening a database reuses that row. Exclude it by ID from person matching and selection; normal creation and rename cannot claim its identity.

Alternative considered: keep names unique and synthesize labels such as `Kevin · acme.com`. This still conflates two people when context is absent and makes a mutable display label carry identity, so it is rejected.

### Use explicit IDs after candidate selection

The People directory and speaker-assignment dialog retain and submit each selected person's ID instead of translating a selection back to a name. Duplicate-name entries show available company/email context and use the ID as a fallback disambiguator. Existing person listings already carry IDs; their rendering and selection behavior must be updated rather than adding a second internal identity.

Add an MCP `search_people` tool that returns matching candidates with `personId`, display name, and available company/email context. `get_person` continues accepting numeric IDs and returning `personId`; an ambiguous string reference reports candidate IDs and context. Person filters continue to accept numeric `PersonRef` values. Action-item writes accept a numeric person reference for assignee/requester while preserving existing string forms; an unknown numeric ID is an explicit error, and an ambiguous name remains unresolved text rather than an assignment.

Accept the same numeric-or-string reference in every `assignees[]` entry; a nonempty array still takes precedence over `assignee`. Key each row by normalized task text and a typed assignee identity: use the resolved ID for a person, and keep cluster, literal text and unassigned identities distinct. Names, array order and renames must not change a selected person's row identity. Persist ambiguous requester text in `requester_text`, parallel to `assignee_text`; expose the fallback in task reads without inventing a person or cluster link. Return role IDs alongside names for resolved parties; keep the write acknowledgement separate from task readback.

Alternative considered: make every agent call use only a free-text name and rely on the ambiguity error. This cannot let an agent inspect and select among candidates, so it is insufficient.

### Automatic attribution does not guess between same-name people

Roster and UIA name resolution shares the same zero/one/many rule. A unique match can bind normally; no match may create the first person from trusted roster data; multiple matches do not bind and do not create another person. A user can resolve the speaker later by choosing the intended person ID.

This rule applies only to name evidence. On re-evaluation revoke a UIA-only binding whose name becomes ambiguous; never revoke a manual or profile binding for that reason. A profile match by person ID still binds immediately unless a manual choice takes precedence.

### Treat IDs as local and revocable at destructive identity boundaries

A person ID remains the same through rename and is canonical only in the current `listen.db`. Merge keeps the survivor ID; deleted and merged-away IDs no longer exist in that database. MCP must never fall back from a missing numeric ID to a name. A reset creates a different database that can reuse the same number: the server cannot distinguish a cached ID from a valid new one. Clients must discard cached references and search again after a reset or database switch. No redirect table or cross-database token is introduced.

### Use a documented clean upgrade, not an in-place migration

The release/upgrade instructions must disclose that the schema change requires resetting the existing local Listen database and its associated `listen_audio` directory; the reset removes meetings, people, voice profiles, and local recordings. The app must detect the incompatible pre-change schema and stop with a clear reset/backup instruction rather than continue with the old unique index. Do not silently delete user data or add a row-by-row migration.

Alternative considered: rebuild the existing people table while preserving all foreign-key relationships. This conflicts with the user's selected clean-upgrade approach and the project's baseline-schema strategy.

## Risks / Trade-offs

- **[Ambiguous roster names may no longer appear as linked attendees]** → Keep their speaker clusters unbound, surface the candidate list in the UI, and allow explicit ID-based assignment.
- **[A clean upgrade removes local history and recordings]** → Provide a clear pre-upgrade warning and backup/reset steps; fail fast on an old schema rather than silently using it.
- **[Cached IDs may identify a different person after reset]** → Report not-found only for absent IDs; document re-selection after a reset even if the old number exists again.
- **[Name aliases can collide with display names]** → Resolve over the combined set of current names and aliases, deduplicate by person ID, and treat more than one distinct ID as ambiguous.

## Migration Plan

No in-place migration is performed. Before using the new version, users must close Listen and its MCP server, back up any data they need, and follow the documented clean-upgrade steps to remove the old `listen.db` and associated `listen_audio` directory. The new version creates a fresh baseline. If the old schema is still present, startup fails with the reset instructions. Rollback requires restoring the user's backup and running the prior application version.
