# listen-speaker-identity Specification

## Purpose

Let a person's voice be recognized across meetings: a profile learned once keeps naming that person's clusters in later meetings and backfills their already-recorded appearances.

## Requirements

### Requirement: Voice profiles are persisted per person and model

The system SHALL persist each person's voice profile on-device as a centroid keyed by the person and by the embedding model that produced it, and SHALL store only a normalized vector, never audio.

#### Scenario: A profile survives the meeting it was learned in

- **WHEN** the user names a cluster in a meeting
- **THEN** that person's profile is written to the local database and is available to later meetings.

#### Scenario: A model change invalidates old profiles

- **WHEN** the bundled speaker model changes to a different model id
- **THEN** previously stored profiles are not matched, and a person stays unrecognized by voice until new audio enrolls a fresh profile.

### Requirement: Naming enrolls a profile

The system SHALL enroll a cluster's voiceprint into a person's profile when that cluster is bound to the person, updating the profile as a weighted running summary of its enrolled clusters.

#### Scenario: Naming a cluster enrolls the voice

- **WHEN** the user names a cluster "John Chen"
- **THEN** that cluster's voiceprint is enrolled into the voice profile of "John Chen".

### Requirement: Cross-meeting matching binds clusters by voiceprint

The system SHALL match every cluster of a new meeting against the stored profiles and bind a cluster to a person only when a single profile exceeds the match threshold by the required margin.

#### Scenario: A known person speaks in a new meeting

- **WHEN** a cluster's voiceprint matches exactly one person's profile at or above the match threshold and leads the runner-up by the required margin
- **THEN** the cluster is bound to that person with name source `profile` and its rows display the person's name.

#### Scenario: Two profiles are too close to call

- **WHEN** two or more persons' profiles fall within the match margin of a cluster
- **THEN** the cluster stays unbound and keeps its `Speaker N` label.

### Requirement: Retroactive association of recorded clusters

The system SHALL, when a profile is created or updated, associate already-recorded clusters that have no binding, match the same model, and exceed the match threshold, marking them with name source `retro` and leaving existing bindings untouched.

#### Scenario: Naming a person backfills earlier meetings

- **WHEN** the user names a person whose voice also appears as an unbound cluster in earlier meetings
- **THEN** those earlier clusters are bound with name source `retro` and their rows display the person's name.

#### Scenario: An existing name is not overwritten

- **WHEN** an earlier cluster is already bound (manually or by UIA)
- **THEN** the retroactive pass leaves that binding unchanged.

### Requirement: Same-person clusters are merged and relabeled

The system SHALL treat two clusters that resolve to the same person as one speaker, merging them and relabeling all rows already written under either cluster key.

#### Scenario: A person is recognized after early rows were written

- **WHEN** a later cluster is identified as the same person as an earlier cluster
- **THEN** both clusters' rows display the person's name, including rows written before the identification, and no duplicate speaker remains.

### Requirement: Voiceprints stay on-device

The system SHALL keep every voice profile and cluster voiceprint on the local device and SHALL never upload them or associate them with any remote service.

#### Scenario: No voiceprint leaves the device

- **WHEN** a profile is enrolled or matched
- **THEN** the only data written is a local centroid vector, and no voiceprint or audio is sent off the device.
