# listen-spaces Specification

## Purpose

Let users organize meetings into named Spaces (collections) by project, subject or matter,
so the record list can be narrowed to one context while unfiled meetings stay reachable
under a built-in "My Notes".

## Requirements

### Requirement: Spaces are named collections shown in the sidebar

The system SHALL let users keep any number of named Spaces, list them in the sidebar, and
SHALL present a built-in "My Notes" item that is not deletable or renameable.

#### Scenario: Spaces appear in the sidebar

- **WHEN** the user has created Spaces
- **THEN** each Space is listed in the sidebar alongside the built-in "My Notes".

### Requirement: A meeting belongs to at most one Space

The system SHALL associate each meeting with zero or one Space, and SHALL treat a meeting
with no Space as belonging to "My Notes".

#### Scenario: Unfiled meetings fall under My Notes

- **WHEN** a meeting has no assigned Space
- **THEN** it appears under "My Notes".

### Requirement: Home shows all meetings, and a Space filters the list

The system SHALL show all meetings on Home by default, and SHALL narrow the list to the
selected Space's meetings when a Space (or "My Notes") is selected.

#### Scenario: Selecting a Space filters the list

- **WHEN** the user selects a Space in the sidebar
- **THEN** the list shows only the meetings assigned to that Space.

#### Scenario: Home shows everything

- **WHEN** the user views Home without selecting a Space
- **THEN** every meeting is shown regardless of Space.

### Requirement: Spaces can be created, renamed and deleted

The system SHALL let a user create a Space, rename it, and delete it; deleting a Space SHALL
return its meetings to "My Notes" rather than deleting them.

#### Scenario: Deleting a Space keeps its meetings

- **WHEN** a user deletes a Space that contains meetings
- **THEN** those meetings still exist and appear under "My Notes".

### Requirement: A meeting can be moved between Spaces

The system SHALL let a user move a meeting into a Space or back to "My Notes".

#### Scenario: Moving a meeting

- **WHEN** a user moves a meeting into a Space
- **THEN** the meeting leaves its previous location and appears in the target Space.

### Requirement: A meeting started in a Space is filed there

The system SHALL let a user start a new meeting from within a Space, and SHALL file that
meeting into the Space when it is created.

#### Scenario: New meeting filed into the open Space

- **WHEN** the user starts a new meeting while a Space is selected
- **THEN** the created meeting belongs to that Space.
