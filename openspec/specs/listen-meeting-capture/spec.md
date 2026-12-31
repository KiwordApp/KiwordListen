# listen-meeting-capture Specification

## Purpose

Define far-end audio capture semantics for Meeting sessions: targeted meetings capture the selected app's process tree for the cleanest audio, while meetings without a detected app fall back to the system render mix so any conferencing tool — including browser-based ones — can be dictated.

## Requirements

### Requirement: Meeting sessions accept an optional target application
Starting a Meeting session SHALL succeed without a selected target application; when no target is selected the session runs in generic mode. Lecture sessions SHALL still require a selected target application.

#### Scenario: Meeting starts with a detected app
- **WHEN** the user starts a Meeting session with a detected application selected
- **THEN** the session starts and its far-end track captures that application's audio

#### Scenario: Meeting starts without a detected app
- **WHEN** the user starts a Meeting session with no application selected
- **THEN** the session starts and its far-end track captures the system render mix

#### Scenario: Lecture without an app is rejected
- **WHEN** the user attempts to start a Lecture session with no application selected
- **THEN** the start is rejected with an error asking to select a target application

### Requirement: Targeted capture binds the selected app's process tree
When a Meeting session targets a detected application, the far-end track SHALL capture audio rendered by that application's process tree, including helper processes spawned by it, and SHALL keep capturing if the call audio moves to another render endpoint during the session.

#### Scenario: Helper process carries the call audio
- **WHEN** the targeted application renders call audio from a child helper process
- **THEN** the far-end track still captures that audio

#### Scenario: Call audio moves to another endpoint
- **WHEN** the targeted application switches its call audio to a different render endpoint mid-session
- **THEN** the far-end track follows the audio to the new endpoint without dropping the session

### Requirement: Generic mode captures the system render mix
A Meeting session started without a target application SHALL capture the mix of the active render endpoint as its far-end track, and SHALL keep capturing when the default render endpoint changes mid-session.

#### Scenario: Browser-hosted meeting is captured
- **WHEN** a meeting runs inside a browser and the user starts a generic Meeting session
- **THEN** the far-end track captures the meeting audio played by the browser

#### Scenario: Default render device changes mid-session
- **WHEN** the user switches the system default output device (e.g. to a headset) during a generic session
- **THEN** the far-end track continues capturing on the new endpoint without ending the session

### Requirement: Targeted capture degrades to the system mix at start
If targeted process capture cannot be activated when a Meeting session starts, the session SHALL still start and the far-end track SHALL capture the system render mix instead of failing the start.

#### Scenario: Process capture activation fails
- **WHEN** the user starts a Meeting session with a selected app and the process capture cannot be activated
- **THEN** the session starts with the far-end track capturing the system render mix

### Requirement: Microphone pairing is best-effort
A Meeting session SHALL start even when the microphone cannot be captured; the session then continues with the far-end track only and the fact is surfaced to the UI. A generic session without a working microphone SHALL still record the system render mix.

#### Scenario: Microphone unavailable
- **WHEN** a Meeting session starts while no usable microphone exists
- **THEN** the session starts far-end-only and the UI surfaces a warning

### Requirement: Capture source is pinned for the session lifetime
The far-end capture source chosen at session start SHALL NOT change because meeting detection reports a different application later; only session metadata such as the title MAY be updated afterwards.

#### Scenario: Detection fires during a generic session
- **WHEN** meeting detection identifies an application while a generic session is running
- **THEN** the session keeps capturing the system render mix and may update its title metadata

### Requirement: Generic sessions fall back to a timestamp title
A Meeting session started without a target application SHALL be titled from its start time.

#### Scenario: Generic session title
- **WHEN** a generic Meeting session starts with no detectable meeting title
- **THEN** the session is titled from its start timestamp

### Requirement: Generic mode discloses system-mix recording
The meeting start UI SHALL disclose, before starting, that leaving the application unselected records the system render mix rather than a single application.

#### Scenario: Start hint without a selection
- **WHEN** no application is selected in the meeting start UI
- **THEN** the UI shows a hint that the system audio mix will be recorded
