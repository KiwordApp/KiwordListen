# Spec Delta

## Purpose

Lets users turn a local audio file into a complete Listen meeting record, so a
meeting recorded elsewhere (or live-captured outside the app) gets the same
transcript, speaker clustering, and history experience as a live session.

## ADDED Requirements

### Requirement: Import a local audio file into a meeting
The system SHALL let the user select a local audio file on this machine and start an
offline import that produces a complete meeting record equivalent to a live-captured
meeting: the same transcript segments, chapter structure, speaker clustering, and
history entry, retrievable through the existing meeting views and skills.

#### Scenario: Successful import
- **WHEN** the user selects a supported file and starts the import
- **THEN** a completed meeting record is created whose segments and speakers are
  retrievable through the existing meeting history and detail views

#### Scenario: Import is discoverable from the meeting UI
- **WHEN** the user is in the Listen meeting module
- **THEN** an import entry is offered that lets them choose an audio file to import

### Requirement: Only 16 kHz mono 16-bit PCM WAV is accepted
The system SHALL accept only 16 kHz mono 16-bit PCM WAV files, and SHALL reject any
other file with a clear message and without creating a meeting record.

#### Scenario: Supported file accepted
- **WHEN** the user selects a 16 kHz mono 16-bit PCM WAV file
- **THEN** the import proceeds

#### Scenario: Unsupported file rejected
- **WHEN** the user selects a file whose sample rate, channel count, or sample format
  is not 16 kHz mono 16-bit PCM
- **THEN** the import is refused with a message stating the expected format, and no
  meeting record is created

### Requirement: Single-track voice clustering yields Speaker N
Imported audio SHALL be processed as one audio stream so that the existing per-side
voice clustering still assigns each line to a `Speaker N` cluster. Because an imported
file carries no meeting window or microphone evidence, clusters SHALL NOT receive
automatic participant names.

#### Scenario: Distinct voices become distinct speakers
- **WHEN** the imported file contains more than one voice
- **THEN** its segments are attributed to distinct `Speaker N` clusters

#### Scenario: No automatic names on import
- **WHEN** an import completes
- **THEN** its speaker clusters carry generated `Speaker N` names only, with no
  automatically assigned participant names

### Requirement: Imported speakers can be named like live ones
The user SHALL be able to rename an imported speaker's cluster through the existing
speaker rename flow, and that name SHALL associate the cluster with a person exactly as
it does for a live meeting.

#### Scenario: Renaming an imported speaker
- **WHEN** the user renames a `Speaker N` cluster of an imported meeting
- **THEN** the chosen name is applied to that cluster's segments and associated with
  the corresponding person

### Requirement: Progress and outcome are reported to the UI
The system SHALL report the import's progress (position and percentage) while it runs
and a terminal outcome (completed or failed) when it ends.

#### Scenario: Progress during import
- **WHEN** an import is running
- **THEN** the UI receives progress updates reflecting how much of the file has been
  processed

#### Scenario: Failed import leaves no completed meeting
- **WHEN** an import ends in failure
- **THEN** the UI is told the import failed and no completed meeting record is left
  behind

### Requirement: Offline import does not lose speaker attribution
The import SHALL run offline (faster than realtime when the machine allows) and SHALL
attribute the same lines a realtime session would, without dropping speaker labels
because decoding outpaces processing.

#### Scenario: Fast import still labels speakers
- **WHEN** a file is imported faster than realtime
- **THEN** its segments still receive the speaker labels the same audio would get live

### Requirement: One session at a time
Starting an import SHALL obey the same single-session rule as live capture: it SHALL
NOT start while another listen session (recording) is active.

#### Scenario: Import refused during a live session
- **WHEN** the user starts an import while a live listen session is active
- **THEN** the import is refused and the active session is unaffected
