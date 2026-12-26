# Spec Delta

## MODIFIED Requirements

### Requirement: Voice profiles are persisted per person and model

The system SHALL persist each person's voice profile on-device as a bounded gallery of up to 4 normalized centroid prototypes keyed by the person and by the embedding model that produced them, and SHALL store only normalized vectors, never audio.

#### Scenario: A profile survives the meeting it was learned in

- **WHEN** the user names a cluster in a meeting
- **THEN** that person's profile is written to the local database and is available to later meetings.

#### Scenario: A model change invalidates old profiles

- **WHEN** the bundled speaker model changes to a different model id
- **THEN** previously stored profiles are not matched, and a person stays unrecognized by voice until new audio enrolls a fresh profile.

#### Scenario: A single person holds voiceprints from different conditions

- **WHEN** confirmed clusters of one person sound different enough that a new one is not close to any existing prototype
- **THEN** the person's profile keeps them as separate prototypes instead of averaging them into one, so each condition stays matchable.

#### Scenario: A full gallery makes room for a new condition

- **WHEN** a confirmed cluster does not match any of a person's 4 prototypes
- **THEN** the prototype carrying the least accumulated weight is replaced by the new sample.

### Requirement: Naming enrolls a profile

The system SHALL enroll a cluster's voiceprint into a person's profile when that cluster is bound to the person: a confirmed enrollment blends into the person's nearest prototype when it is close enough and otherwise starts a new prototype, weighted by the cluster's usable speech duration so a long clean cluster outweighs a short or overlapping one. The enrollment SHALL happen as soon as the cluster is named during a live meeting, not only when the meeting stops.

#### Scenario: Naming a cluster enrolls the voice

- **WHEN** the user names a cluster "John Chen"
- **THEN** that cluster's voiceprint is enrolled into the voice profile of "John Chen".

#### Scenario: A naming during a live meeting enrolls before the meeting ends

- **WHEN** the user names a cluster while the meeting is still recording
- **THEN** the person's profile already holds that cluster's voiceprint, and another meeting started right after can match it.

#### Scenario: A differently captured voiceprint joins as its own prototype

- **WHEN** a confirmed cluster's voiceprint is not close to any prototype of the person
- **THEN** it is stored as a separate prototype of that person rather than blended into an existing one.

#### Scenario: Short or overlapping speech barely moves a prototype

- **WHEN** a confirmed cluster has little non-overlapping speech
- **THEN** its enrollment weight is small relative to a long clean cluster, so the prototype's stored voiceprint moves little.

### Requirement: Cross-meeting matching binds clusters by voiceprint

The system SHALL match every cluster of a new meeting against all stored prototypes and bind a cluster to a person only when one person's best prototype score exceeds the match threshold by the required margin.

#### Scenario: A known person speaks in a new meeting

- **WHEN** a cluster's voiceprint matches exactly one person's best prototype at or above the match threshold and leads the best score of every other person by the required margin
- **THEN** the cluster is bound to that person with name source `profile` and its rows display the person's name.

#### Scenario: Two profiles are too close to call

- **WHEN** two or more persons' profiles fall within the match margin of a cluster
- **THEN** the cluster stays unbound and keeps its `Speaker N` label.

#### Scenario: A person's other prototypes do not compete with their own best match

- **WHEN** two prototypes of the same person both match a cluster
- **THEN** they count as that one person and do not split the margin.

### Requirement: An automatic name enrolls at low weight

The system SHALL enroll a cluster's voiceprint when the cluster is named only by an automatic roster guess, seeding at most one zero-weight prototype on a person with no confirmed prototype, keeping the person immediately usable for matching while recording it as unconfirmed rather than as a confirmed sample.

#### Scenario: A guess-seeded profile is immediately matchable

- **WHEN** a cluster is named only by an automatic guess
- **THEN** the same voice is recognized from that person's profile in a later meeting, before any user has confirmed the name.

#### Scenario: A repeated guess does not accumulate

- **WHEN** the same automatic name is applied to the same cluster more than once
- **THEN** the profile still holds a zero-weight seed and its stored voiceprint does not move toward the guess again.

#### Scenario: A guess does not add a prototype to a confirmed profile

- **WHEN** an automatic guess enrolls a person whose profile already holds a confirmed prototype
- **THEN** no prototype is added or changed.

### Requirement: A confirmed name takes over the profile

The system SHALL record a user-confirmed name - a typed name or an accepted automatic name - as a confirmed sample, so a person's own naming replaces a guess-seeded prototype instead of being averaged with it.

#### Scenario: Confirming an automatic name replaces the guess

- **WHEN** a cluster carries an automatic name and the user accepts it or types the name again
- **THEN** the person's guess-seeded prototype is replaced by the confirmed voiceprint and counts confirmed weight.
