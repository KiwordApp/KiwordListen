# Spec Delta

## Purpose

Persist each listen session's audio so a completed meeting can be replayed, and
give the user control over whether recordings are kept and for how long.

## ADDED Requirements

### Requirement: A finished session's mixed audio is saved

The system SHALL save each listen session's mixed audio - the same 16 kHz mono
stream that was transcribed - to a compressed local file when the session ends,
so a completed meeting can be replayed.

#### Scenario: A live session is saved

- **WHEN** a live listen session (Meeting or Lecture) stops normally
- **THEN** its mixed audio is written to a local file associated with that meeting

#### Scenario: An imported session is saved

- **WHEN** an import session completes
- **THEN** the audio it processed is saved the same way as a live session

#### Scenario: A discarded session leaves no recording

- **WHEN** a session is discarded instead of stopped
- **THEN** no audio file is kept for it

#### Scenario: A paused and resumed session records continuously

- **WHEN** a session is paused and later resumed
- **THEN** the saved recording covers the whole session as one continuous file, with later audio at its session-relative position

### Requirement: A recording is associated with its meeting

The system SHALL associate each saved recording with the meeting it belongs to,
so the meeting's detail view can determine whether a recording exists and reach
its audio, and SHALL reflect that a recording is missing without failing.

#### Scenario: A meeting reports its recording

- **WHEN** a meeting that has a saved recording is opened
- **THEN** the system exposes that a recording exists and lets the UI reach it

#### Scenario: A missing recording degrades gracefully

- **WHEN** a meeting's recording file is absent or unreadable
- **THEN** the meeting still opens with its transcript and reports no playable recording, without error

### Requirement: Deleting a meeting deletes its recording

The system SHALL delete a meeting's audio file when that meeting is deleted.

#### Scenario: Deleting a meeting removes its audio

- **WHEN** the user deletes a meeting that has a saved recording
- **THEN** the audio file is removed from disk along with the meeting record

### Requirement: A recording can be deleted independently of its meeting

The system SHALL let the user delete a meeting's recording on its own, without
deleting the meeting, its transcript, or its line highlights, and SHALL reflect
that the meeting no longer has a playable recording.

#### Scenario: Deleting a recording keeps the meeting

- **WHEN** the user deletes a recording from a meeting that has one
- **THEN** the audio file and its recording metadata are removed while the meeting, its transcript, and its highlights remain intact

#### Scenario: A meeting reports no recording after its audio is deleted

- **WHEN** the user opens a meeting whose recording was deleted on its own
- **THEN** the detail view shows no playback controls and remains usable

### Requirement: A master switch controls recording

The system SHALL provide a setting that turns audio saving on or off, and SHALL
honor it when a session starts.

#### Scenario: Saving is off

- **WHEN** the master switch is off
- **THEN** subsequent sessions are stored without an audio file and leave no recording behind

#### Scenario: Saving is on

- **WHEN** the master switch is on
- **THEN** a started session saves its audio as described above

### Requirement: Recordings are pruned by a retention window

The system SHALL provide a retention setting that removes recordings older than
the configured window, and SHALL NOT remove a meeting or its transcript when a
recording is pruned.

#### Scenario: An expired recording is pruned

- **WHEN** a retention window is configured and a recording is older than it
- **THEN** the recording file and its recording metadata are removed

#### Scenario: Retention is unlimited

- **WHEN** retention is set to keep recordings indefinitely
- **THEN** no recording is pruned automatically

#### Scenario: Pruning keeps the meeting

- **WHEN** a recording is pruned by retention
- **THEN** the meeting and its transcript remain intact and the meeting reports no playable recording
