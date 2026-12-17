# listen-speaker-attribution Specification

## Purpose

Make naming timely during a live meeting: apply a name as soon as the evidence for it exists, and never make a person wait on the meeting software's warm-up when their voice is already known.

## Requirements

### Requirement: A profile match names a cluster without the UIA warm-up

The system SHALL bind and display a cluster as soon as it matches a stored voice profile, independent of the warm-up that guards UIA-derived naming.

#### Scenario: A known person speaks at the start of a meeting

- **WHEN** a meeting starts and a cluster's voiceprint matches a stored profile
- **THEN** the cluster displays the person's name immediately, before the UIA warm-up window has elapsed.

#### Scenario: An unknown person still waits for UIA evidence

- **WHEN** a cluster matches no profile
- **THEN** it keeps its `Speaker N` label until the UIA-evidence gate is met.

### Requirement: The UIA auto-naming gate is shortened

The system SHALL evaluate UIA-evidence auto-naming over a shorter window than the current fixed multi-minute warm-up, so a participant is named soon after they have spoken enough to qualify.

#### Scenario: A participant is named sooner than before

- **WHEN** a far-side participant meets the coverage and voiced-duration gates within the shortened window
- **THEN** the cluster is auto-named well before the previous warm-up would have elapsed, and the naming still requires a unique candidate that clears the coverage floor.

### Requirement: Naming sources have a defined precedence

The system SHALL apply the most authoritative available name for a cluster - an explicit user name over a profile match over a UIA-derived name - and SHALL NOT overwrite a more authoritative binding with a less authoritative one.

#### Scenario: UIA does not overwrite a user name

- **WHEN** a cluster is manually named and UIA later suggests a different name
- **THEN** the manual name is kept and no binding is written from the UIA suggestion.

#### Scenario: A profile match is not overwritten by a UIA guess

- **WHEN** a cluster is bound by a profile match and UIA later suggests a different name
- **THEN** the `profile` binding is kept.
