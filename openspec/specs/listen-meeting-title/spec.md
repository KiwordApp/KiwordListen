# listen-meeting-title Specification

## Purpose

Gives each meeting a recognizable name — the subject the conference app already
exposes — instead of a bare timestamp, lets the user correct it, and makes meeting
titles searchable, so meetings are identifiable and discoverable in history and exports.

## Requirements

### Requirement: A Meeting session is named from the conference app
The system SHALL, when a Meeting session starts and the target process exposes a
recognized meeting subject (either already confirmed by the background monitor or
classified on demand from that process's current windows), persist that subject as the
meeting's title.

#### Scenario: Joining a detected meeting names the record
- **WHEN** a Meeting session starts for an app whose current window subject is `weekly sync`
- **THEN** the created meeting's title is `weekly sync`

#### Scenario: Starting from the application picker also captures the name
- **WHEN** the user starts a Meeting session by selecting a conference app for which a
  subject is currently detected
- **THEN** the created meeting's title is that detected subject

#### Scenario: Auto-detection disabled or debounce still pending
- **WHEN** the user starts a Meeting session for a conference app whose window currently
  exposes a subject while automatic meeting detection is turned off or has not yet
  completed its debounce polls
- **THEN** the system classifies that process's windows on demand and persists the
  extracted subject as the meeting's title

### Requirement: A meeting without a detected name falls back to the timestamp title
The system SHALL title a session with the existing timestamp form (`YYYY-MM-DD HH:MM`)
when no non-empty subject is available, which includes Dictation, Lecture, and
file-import sessions and a Meeting whose target process has no current subject.

#### Scenario: Non-meeting modes keep the timestamp title
- **WHEN** a Dictation, Lecture, or import session starts
- **THEN** the meeting's title is the timestamp form

#### Scenario: Meeting without a detected subject falls back
- **WHEN** a Meeting session starts and no non-empty subject is available for the target
  process
- **THEN** the meeting's title is the timestamp form

### Requirement: The title is the meeting's display name everywhere
The stored title SHALL be shown as the meeting's name in the History list, the detail
header, and exported documents.

#### Scenario: Captured name shown in history
- **WHEN** a meeting with a captured name is listed or opened
- **THEN** its name, not the timestamp, is shown

### Requirement: The user can rename a meeting
The system SHALL let the user edit a meeting's title from the History detail view and
SHALL persist the edited title on the meeting record. Before persistence, control
characters and line breaks SHALL be collapsed to spaces and leading/trailing whitespace
trimmed; an empty result SHALL be refused.

#### Scenario: Renaming a meeting
- **WHEN** the user edits a meeting's title and confirms
- **THEN** the normalized new title is stored and shown in both the list and the detail header

#### Scenario: Empty or whitespace-only title is refused
- **WHEN** the user clears the title (or enters only whitespace/control characters) and confirms
- **THEN** the rename is refused and the previous title is kept

### Requirement: Meetings are searchable by title
The History text search SHALL match a meeting's stored title in addition to its
transcript segments, combining whitespace-separated query terms with logical AND
case-insensitively.

#### Scenario: Searching by captured or renamed title
- **WHEN** the user enters a search query matching a meeting's stored title (even if
  the terms never appear in the transcript or the meeting has no segments)
- **THEN** that meeting appears in the search results

### Requirement: A stored title is never overwritten by later detection
A captured name SHALL be written once when the meeting is created; later detection
results, including a subject change while the meeting runs, SHALL NOT overwrite the
persisted title.

#### Scenario: Subject changes after the record exists
- **WHEN** the detected subject changes after the meeting record was created
- **THEN** the stored title stays as first captured, or as the user last renamed it
