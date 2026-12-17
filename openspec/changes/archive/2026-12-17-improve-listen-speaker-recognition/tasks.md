# Tasks

## 1. Additive schema

- [x] 1.1 Add `meeting_speaker_centroids(meeting_id, cluster_key, model_id, centroid)` and `voice_profiles(person_id, model_id, centroid, sample_count, updated_at)` to `BASELINE_SCHEMA_SQL` with the two primary keys and any needed indexes; verify the storage schema test lists both new tables after `StorageManager::open_at` on a fresh temp DB and that opening a pre-existing DB picks them up by `IF NOT EXISTS`.
- [x] 1.2 Add a `PROFILE_MODEL_ID` constant for the bundled model file and a centroid encode/decode helper (`f32` little-endian, unit-normalized); verify a round-trip unit test preserves the vector and a non-unit input is normalized.

## 2. Cluster voiceprints

- [x] 2.1 Add `WindowClusterer::centroid(key)` and `Diarization::centroid(side, key)` returning a resolved cluster's unit-normalized centroid; verify a unit test that a cluster created from known embeddings returns a centroid whose cosine to the input is `>=` the cluster's assign threshold.
- [x] 2.2 At stop, write every cluster's centroid and `PROFILE_MODEL_ID` into `meeting_speaker_centroids`; verify a session/storage fixture test that a finished meeting has one centroid row per surviving cluster, unit-normalized, and that merged-away keys are absent.

## 3. Voice profiles and enrollment

- [x] 3.1 Add `listen/voice/profiles.rs` with `enroll(person, model, centroid)` implementing the weighted running mean capped at 50 and `match(model, centroid)`, plus read helpers; verify unit tests cover the weighted mean, the cap, and that `kind = 'shared'` people are skipped.
- [x] 3.2 Enroll on binding: enroll the cluster's centroid whenever `Cluster::bind` writes a `manual` / `profile` binding and the centroid is known, and sweep newly-persisted centroids at stop for already-bound clusters; verify a test that naming a cluster writes one profile row with `sample_count = 1` and its centroid.

## 4. Cross-meeting matching

- [x] 4.1 Implement matching against the active model's profiles with the shared constants block (`T_match = 0.60`, `margin = 0.05`), accepting only a unique best candidate that clears the margin; verify unit tests for a clear match, an ambiguous pair that stays unbound, and a below-threshold score.
- [x] 4.2 Bind a matched cluster with `name_source = 'profile'` on the live tick and in the final pass at stop, independent of the UIA warm-up; verify a test that a known person's cluster is bound by profile while the UIA gate has not elapsed, and that an unmatched cluster keeps its `Speaker N` label.

## 5. Retroactive association

- [x] 5.1 On a profile create or update, run one scan that binds every unbound cluster of the same `model_id` clearing the gate with `name_source = 'retro'`; verify a test that naming a person binds an earlier meeting's unbound cluster by retro and leaves already-bound clusters unchanged.

## 6. Same-person consolidation

- [x] 6.1 When a cluster's profile match equals the person already bound to another cluster in the same meeting, merge them via `merge_keys`; verify a test that a late match relabels rows written under the earlier cluster key and leaves one surviving speaker.

## 7. Timely naming and precedence

- [x] 7.1 Lower `AUTO_NAME_WARMUP_MS` (keep the 10s tick and the final pass) and confirm profile matching runs on the live tick; verify the warm-up tests are updated and pass and that the final stop pass is unchanged.
- [x] 7.2 Enforce precedence `manual > profile > uia` on every bind path so auto-naming never overwrites a `manual` or `profile` binding; verify a test that a UIA suggestion is rejected for a cluster already bound by `manual` or `profile`.

## 8. Integration

- [x] 8.1 Verify the end-to-end two-meeting scenario through the storage-layer tests or a scripted session run: a person named in one meeting is auto-named by profile in the next, an earlier meeting's matching cluster is backfilled by retro, and a same-person late match merges without leaving a duplicate speaker.
- [x] 8.2 Confirm no command, event, or `src/bindings.ts` change is needed by running `bun run bindings:generate` in `handy_core/` and checking the diff is empty.

## Workflow follow-up

- Archive the change after review once implementation is complete.
