# Spec Delta

## MODIFIED Requirements

### Requirement: Import a local audio file into a meeting

The system SHALL let the user choose a local audio or video file on this machine
and start an offline import that produces a complete meeting record equivalent to
a live-captured meeting: the same transcript segments, chapter structure, speaker
clustering, and history entry, retrievable through the existing meeting views and
skills. The user SHALL be able to start the import from the meeting module and by
dropping a file onto the window.

#### Scenario: Successful import

- **WHEN** the user selects a supported file and starts the import
- **THEN** a completed meeting record is created whose segments and speakers are
  retrievable through the existing meeting history and detail views

#### Scenario: Import is discoverable from the meeting UI

- **WHEN** the user is in the Listen meeting module
- **THEN** an import entry is offered that lets them choose an audio or video file
  to import

#### Scenario: Dropping a file onto the window starts an import

- **WHEN** the user drops a file onto the window
- **THEN** the app requests an import of that file with the same flow the picker
  uses, and the import does not start while another session is active

### Requirement: Supported audio and video files are accepted

The system SHALL accept any audio or video file the shared file decoder supports
(common containers such as mp3, m4a, aac, wav, flac, ogg, oga, opus, aif, aiff,
mp4, m4v, mov, and webm), decoding it to 16 kHz mono before the session starts.
The system SHALL reject a file it cannot decode, or one that contains no audio,
with a clear message and without creating a meeting record.

#### Scenario: Supported file accepted

- **WHEN** the user selects a file the shared decoder supports
- **THEN** the import proceeds

#### Scenario: Unsupported or unreadable file rejected

- **WHEN** the user selects a file the decoder cannot read, or one that contains no
  audio
- **THEN** the import is refused with a clear message and no meeting record is
  created

## RENAMED Requirements

- FROM: `### Requirement: Only 16 kHz mono 16-bit PCM WAV is accepted`
- TO: `### Requirement: Supported audio and video files are accepted`
