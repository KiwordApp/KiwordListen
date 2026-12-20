# Spec Delta

## Purpose

Play a meeting's saved audio and keep its transcript in sync, so a user can hear
any line in its original voice and review the moments they care about.

## ADDED Requirements

### Requirement: A meeting's recording can be played

The system SHALL let the user play a meeting's saved recording from the meeting
detail view, with a control to start or pause playback and a visible position and
duration.

#### Scenario: A meeting with a recording offers playback

- **WHEN** the user opens a meeting that has a saved recording
- **THEN** the detail view shows playback controls together with the position and total duration

#### Scenario: A meeting without a recording offers no playback

- **WHEN** the user opens a meeting that has no saved recording
- **THEN** the detail view shows no playback controls and remains usable

### Requirement: Clicking a transcript line seeks the player

The system SHALL, when the user clicks a transcript line, seek the player to that
line's start within the session and begin playback from there.

#### Scenario: Clicking a line plays from that line

- **WHEN** the user clicks a transcript line while the meeting's recording is available
- **THEN** playback starts at the line's start time

#### Scenario: The seek position matches the line's time

- **WHEN** a line is clicked
- **THEN** the playback position corresponds to that line's start offset relative to the session's start, so the heard audio matches the clicked line

### Requirement: The line being played is highlighted

The system SHALL highlight the transcript line whose time range contains the
current playback position and bring it into view.

#### Scenario: Playback highlights the current line

- **WHEN** playback advances into a transcript line's time range
- **THEN** that line is visually highlighted as the current line

#### Scenario: The current line is scrolled into view

- **WHEN** the highlighted line is outside the visible area
- **THEN** the view scrolls so the line becomes visible

#### Scenario: The highlight clears when playback stops

- **WHEN** playback is paused or stopped
- **THEN** no line is shown as the current line

### Requirement: Transcript lines can be marked as highlights

The system SHALL let the user mark and unmark individual transcript lines as
highlights, SHALL persist the marks with the meeting, and SHALL let the user
review only the marked lines.

#### Scenario: Marking a line

- **WHEN** the user marks a transcript line as a highlight
- **THEN** the line is shown as marked and the mark is stored with the meeting

#### Scenario: Unmarking a line

- **WHEN** the user unmarks a previously marked line
- **THEN** the mark is removed and the change is stored

#### Scenario: Marks persist across sessions

- **WHEN** the user reopens a meeting after marking lines
- **THEN** the previously marked lines are still shown as marked

#### Scenario: Reviewing marks

- **WHEN** the user chooses to review highlights
- **THEN** only the marked lines are shown
