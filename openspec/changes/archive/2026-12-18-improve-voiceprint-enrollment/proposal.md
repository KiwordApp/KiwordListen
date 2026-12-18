# Proposal

## Why

Cross-meeting speaker recognition exists, but a meeting teaches it nothing while it runs: a cluster's voiceprint is persisted only when the meeting stops, so naming a cluster mid-meeting enrolls no voice until then, and a roster (UIA) name never enrolls at all. A fresh install therefore has an empty voice gallery and never recognizes anyone - which is exactly the reported symptom: a live meeting stays `Speaker 1`, and no profile is ever written even after a person is clearly identified.

## What Changes

- Persist a far cluster's live voiceprint **during** the meeting, not only at stop, so a naming that happens mid-meeting can enroll immediately instead of waiting for the meeting to end.
- Enroll a name that only an automatic (UIA) guess produced, at **low weight**: immediately usable for cross-meeting matching, but recorded as unconfirmed and replaced outright by the first name a person gives or confirms.
- Treat a **confirmed** name - the user types a name or accepts an automatic one - as full weight, so a person's own naming dominates a guess.
- A UIA-derived enrollment SHALL NOT backfill recorded clusters (no retroactive association).
- Additive behavior only: no schema change. It reuses `meeting_speaker_centroids` / `voice_profiles`, and the existing `voice_profiles.sample_count` column becomes the "confirmed sample" count (`0` = seeded by an unconfirmed name).

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `listen-speaker-identity`: "Naming enrolls a profile" is extended - enrollment happens as soon as a cluster is named in a live meeting, and a name that is only an automatic guess also enrolls, at low weight, until it is confirmed.

## Impact

- Rust: `listen/session.rs` (the naming tick persists the live cluster voiceprints), `listen/voice/profiles.rs` (`enroll` distinguishes a confirmed name from a guess and skips retroactive association for a guess), `listen/storage/clusters.rs` (`enroll_binding` accepts the `uia` source; `confirm_meeting_speaker` solidifies the enrollment), plus a small storage read to list a meeting's far clusters.
- Frontend: none - naming stays driven by the existing rename / confirm commands, and no event or `src/bindings.ts` change is expected.
- Data: no schema change; a pre-existing `voice_profiles` row is unaffected, and `sample_count = 0` now has the meaning "unconfirmed (guess-seeded)".
- Privacy: unchanged - a normalized vector on-device only, never audio.
