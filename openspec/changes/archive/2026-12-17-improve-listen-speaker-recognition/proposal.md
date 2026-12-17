# Proposal

## Why

Meeting mode already diarizes far-end speech into `Speaker N` clusters and auto-names them from UIA, but identity does not survive a single meeting. Nothing persists a voice, so the same person returns as an anonymous `Speaker N` in every new meeting, and a cluster named late never unifies rows already written under a different cluster. A real meeting shows both symptoms at once: `John Chen` is recognized while the earlier `Speaker 1` keeps its placeholder, and a participant recognized minutes late stays `Speaker 1` until the UIA warm-up passes.

The legacy change `docs/openspec/changes/add-listen-voice-speaker-attribution` designed exactly this (`voice_profiles`, `name_source = 'profile' | 'retro'`) but it was never built: nothing stores a voiceprint, `name_source` is only ever written as `manual` or `uia`, and a finished meeting keeps no centroid, so past clusters cannot be re-matched.

## What Changes

- Persist each meeting's cluster voiceprints - a normalized centroid plus the model id that produced it - in a new table, so the clusters of a finished meeting can be re-matched later.
- Add a cross-meeting **voice-profile gallery** keyed by person and by model, and **enroll** a cluster's voiceprint into a person's profile whenever a cluster is named.
- **Match** a new meeting's clusters against the gallery and bind them with `name_source = 'profile'`, without waiting for the UIA warm-up.
- **Retro-associate** still-unbound clusters of already-recorded meetings when a profile is created or updated, marking them `name_source = 'retro'`.
- **Consolidate same-person clusters**: when a cluster resolves to a person already bound to another cluster, merge the two and relabel the rows already written under either key, reusing the existing merge path.
- Make naming **timely**: run profile matching from the first cluster instead of after a fixed warm-up, and lower the UIA auto-naming gate.
- **Additive only**: two new tables and no column changes, so existing `listen.db` files keep working through the existing `IF NOT EXISTS` convention with no migration or rebuild. No audio is ever stored - only a normalized vector.

## Capabilities

### New Capabilities

- `listen-speaker-identity`: persistent per-person voice profiles - enrollment, cross-meeting matching, retroactive association - and same-person cluster consolidation with relabeling.
- `listen-speaker-attribution`: timely naming and identity application during a live meeting - profile-priority matching that bypasses the UIA warm-up, a shorter UIA auto-naming gate, and source precedence.

### Modified Capabilities

None. Historical requirements live in the legacy `docs/openspec/changes/add-listen-voice-speaker-attribution` change; `openspec/specs/` has no baseline capability to modify yet.

## Impact

- Rust: new tables in `listen/storage.rs`; new `listen/voice/profiles.rs` (read / upsert / enroll / match); `listen/storage/clusters.rs` (persist centroids, enroll and match on bind, retro, merge on match); `listen/voice/window.rs` and `listen/voice/identity.rs` (expose a resolved cluster's centroid); `listen/session.rs` (naming cadence and gate).
- Frontend: none. A bound cluster already resolves to its name through the `resolved_listen_segments` view, and naming stays driven by the existing rename / confirm commands.
- Data: two additive tables; no migration, no rebuild; older meetings simply have no voiceprint and are not re-matched.
- Privacy: a voiceprint is biometric data; the gallery is on-device only and stores a normalized vector, never audio.
- Depends on the legacy `add-listen-voice-speaker-attribution` (stages 1-5 shipped).
