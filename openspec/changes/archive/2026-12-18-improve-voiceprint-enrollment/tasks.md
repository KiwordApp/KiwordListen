# Tasks

## 1. Live cluster voiceprints

- [x] 1.1 Add a storage read that lists a meeting's surviving far cluster keys, and use it to persist each cluster's live centroid with the existing `profiles::save_meeting_centroids` upsert; verify a storage test that a meeting with two far clusters gets one unit-normalized centroid row per cluster and that a repeat write updates in place.
- [x] 1.2 Extract the tick's persistence into an `auto_names` helper mirroring `bind_profile_matches` (a `storage`, `meeting`, centroid closure signature) and call it on the naming tick **before** `bind_profile_matches` and the UIA pass; verify a unit test that after the helper runs a naming of one of those clusters enrolls that cluster's voiceprint with no stop-time sweep, plus `cargo check`.

## 2. Confirmed and guess enrollment

- [x] 2.1 Give `profiles::enroll` a confirmed-vs-guess distinction: a confirmed sample blends at weight `sample_count` and grows it toward `MAX_SAMPLES`, while a guess writes the voiceprint only when `sample_count == 0` and leaves it at 0; verify unit tests for the confirmed blend and cap, for a guess seeding an empty profile, and for a repeated guess leaving the profile unchanged.
- [x] 2.2 Run the retroactive pass (`retro_bind`) only for a confirmed enrollment; verify a test that a guess-only enrollment binds no earlier meeting's unbound cluster, while a confirmed enrollment still backfills one (keep the existing retro test green).

## 3. Bind paths

- [x] 3.1 Accept the `uia` source in `enroll_binding` as a guess and cover `uia` in the stop-time `enroll_meeting_bindings` sweep, keeping `retro` out of both; verify tests that an automatically named cluster enrolls a profile with `sample_count == 0` and that a `retro` binding still enrolls nothing.
- [x] 3.2 Make `confirm_meeting_speaker` bind through `Cluster::bind(..., "manual", None)` instead of the raw `UPDATE`; verify a test that confirming an automatic name raises the person's `sample_count` from 0 to 1 and replaces the stored voiceprint with that cluster's.

## 4. Integration

- [x] 4.1 Cover the whole flow in one storage-layer test: an automatic name seeds a profile that matches the voice in a later meeting but backfills nothing earlier, and a user naming the cluster next time makes it a confirmed sample that does backfill; verify `cargo test --lib listen::` passes.
- [x] 4.2 Confirm no command, event, or `src/bindings.ts` change is needed by running `bun run bindings:generate` in `handy_core/` and checking the diff is empty.

## Workflow follow-up

- Archive the change after review once implementation is complete.
