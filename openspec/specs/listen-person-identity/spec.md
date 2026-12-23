# listen-person-identity Specification

## Purpose

Give each person an identity independent of their display name so same-name people remain distinct in Listen and can be referenced unambiguously by users and agents.

## Requirements

### Requirement: Person identity is independent of display name

The system SHALL identify each person by a distinct database-local person ID and SHALL allow different people to share the same display name.

#### Scenario: Two people share a display name

- **WHEN** a user creates or renames two distinct people to "Kevin"
- **THEN** both people remain separate records with different person IDs and neither operation merges them.

#### Scenario: A user creates a person with an existing name

- **WHEN** a user creates a person whose display name already exists
- **THEN** the system makes clear that a separate person will be created and requires the user to confirm that choice.

#### Scenario: A person's display name changes

- **WHEN** a person is renamed
- **THEN** the person's ID remains unchanged and continues to identify that person.

### Requirement: The unknown speaker is a system record

The system SHALL initialize exactly one unknown-speaker record per database, identify it independently of its display name, and exclude it from person lookup and assignment choices.

#### Scenario: First and subsequent opens

- **WHEN** a new database is opened, closed, and opened again
- **THEN** both opens succeed and unassigned speech uses the same system record on both opens.

#### Scenario: A display label is used as a person reference

- **WHEN** a caller creates or looks up an ordinary person using the unknown speaker's display label
- **THEN** the operation never returns the system record as an ordinary person or changes which record represents unassigned speech.

### Requirement: People lookup exposes disambiguating person references

The system SHALL provide people lookup results containing each candidate's person ID, display name, and available company or email context already exposed by People and MCP.

#### Scenario: An agent searches for a repeated name

- **WHEN** an agent searches for "Kevin" and multiple people match
- **THEN** the result contains a separate candidate for each person, with a distinct person ID and available company or email context.

#### Scenario: A lookup has no secondary context

- **WHEN** multiple matching people have no company or email context
- **THEN** the lookup still returns their distinct person IDs and does not collapse them into one result.

### Requirement: Ambiguous name references require explicit selection

The system SHALL resolve a name-only person reference only when it matches exactly one person. Interactive and MCP lookups SHALL report ambiguity with candidate IDs. Neither automatic ingestion nor a task write SHALL select or create a person implicitly on ambiguity.

#### Scenario: A name uniquely identifies one person

- **WHEN** a name-only reference matches exactly one person
- **THEN** the reference resolves to that person's ID.

#### Scenario: A name matches multiple people

- **WHEN** an interactive or MCP person lookup by name matches multiple people
- **THEN** the system reports the candidate IDs and requires the caller or user to select one.

### Requirement: Person-directed agent references use person IDs

The system SHALL accept a person ID for person-specific agent queries and action-item assignments and SHALL include the same ID in returned person references.

#### Scenario: An agent follows a selected candidate

- **WHEN** an agent selects a candidate from people lookup and calls `get_person` with its person ID
- **THEN** the returned record belongs to that exact person, even when other people have the same name.

#### Scenario: An agent assigns an action item to a selected candidate

- **WHEN** an agent writes an action item with a selected person's ID as its assignee or requester
- **THEN** the action item is linked to that exact person and its returned person reference contains the same ID.

#### Scenario: Two same-name people share a task

- **WHEN** an agent writes the same task with both people's numeric IDs in `assignees` and later writes the full list again with the IDs in reverse order
- **THEN** each person has a separate task row, both links remain correct, and each row retains its original task ID.

#### Scenario: A task names an ambiguous party

- **WHEN** an agent writes an ambiguous name as an assignee or requester without selecting a person ID
- **THEN** the task is saved with the supplied name as text for that role, and subsequent task reads return that text without a person ID or cluster binding for that role.

#### Scenario: An agent uses a stale or unknown ID

- **WHEN** an agent requests a person ID that does not exist in the current local database
- **THEN** the system returns an explicit not-found error and does not fall back to name matching.

### Requirement: The People directory distinguishes same-name records

The People directory SHALL provide visible secondary context for people with the same display name while preserving their separate records and actions.

#### Scenario: A user views people with the same name

- **WHEN** the People directory contains multiple people named "Kevin"
- **THEN** each entry remains independently selectable and shows available company or email context to distinguish it.

#### Scenario: A same-name person has no secondary context

- **WHEN** a same-name person has no company or email context
- **THEN** the directory uses the distinct person ID as the fallback disambiguator and keeps the entry independently selectable.

### Requirement: Person IDs are local database references

The system SHALL treat person IDs as unique only within the current local Listen database and SHALL NOT represent them as globally portable identity identifiers.

#### Scenario: An agent uses an ID with another database

- **WHEN** an agent uses a person ID with a different local Listen database
- **THEN** the ID is interpreted only against that database and does not assert that the local record is the same real-world person as in the source database.

#### Scenario: A clean reset reuses a numeric ID

- **WHEN** the database is reset and a new person receives a number used by a previous person
- **THEN** a lookup by that number returns the new local person, not a stale-ID error; upgrade instructions SHALL tell agents and users to discard cached references and search again before follow-up queries or assignments.

#### Scenario: A person is merged into another person

- **WHEN** a user explicitly merges one person into a surviving person
- **THEN** the survivor's ID remains canonical and the merged person's ID is no longer accepted as a person reference.
