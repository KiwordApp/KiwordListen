# Spec Delta

## MODIFIED Requirements

### Requirement: Naming enrolls a profile

The system SHALL enroll a cluster's voiceprint into a person's profile when that cluster is bound to the person, updating the profile as a weighted running summary of its enrolled clusters. The enrollment SHALL happen as soon as the cluster is named during a live meeting, not only when the meeting stops.

#### Scenario: Naming a cluster enrolls the voice

- **WHEN** the user names a cluster "John Chen"
- **THEN** that cluster's voiceprint is enrolled into the voice profile of "John Chen".

#### Scenario: A naming during a live meeting enrolls before the meeting ends

- **WHEN** the user names a cluster while the meeting is still recording
- **THEN** the person's profile already holds that cluster's voiceprint, and another meeting started right after can match it.

## ADDED Requirements

### Requirement: An automatic name enrolls at low weight

The system SHALL enroll a cluster's voiceprint when the cluster is named only by an automatic roster guess, keeping the profile immediately usable for matching while recording it as unconfirmed rather than as a confirmed sample.

#### Scenario: A guess-seeded profile is immediately matchable

- **WHEN** a cluster is named only by an automatic guess
- **THEN** the same voice is recognized from that person's profile in a later meeting, before any user has confirmed the name.

#### Scenario: A repeated guess does not accumulate

- **WHEN** the same automatic name is applied to the same cluster more than once
- **THEN** the profile still counts zero confirmed samples and its stored voiceprint does not move toward the guess again.

### Requirement: A confirmed name takes over the profile

The system SHALL record a user-confirmed name - a typed name or an accepted automatic name - as a confirmed sample, so the profile's confirmed count increases and a person's own naming replaces a guess-seeded voiceprint.

#### Scenario: Confirming an automatic name replaces the guess

- **WHEN** a cluster carries an automatic name and the user accepts it or types the name again
- **THEN** the person's profile counts a confirmed sample and carries that cluster's voiceprint instead of the unconfirmed one.

### Requirement: An unconfirmed guess does not backfill earlier meetings

The system SHALL NOT use an enrollment that came only from an automatic guess to associate clusters that are already recorded.

#### Scenario: A guess does not relabel recorded clusters

- **WHEN** only an automatic guess enrolls a person's voice
- **THEN** no earlier meeting's cluster is bound to that person by that enrollment.
