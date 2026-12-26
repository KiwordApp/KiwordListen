# Tasks

## 1. Prototype table

- [x] 1.1 Add `voice_profile_prototypes(id, person_id, model_id, centroid, weight, updated_at)` with `CHECK (weight >= 0)`, the person/model index, and the `people` cascade to `BASELINE_SCHEMA_SQL`; remove the `voice_profiles` definition and swap it for the new table name in `schema_contains_all_tables_and_triggers`; verify `cargo test listen::storage::tests::schema_contains_all_tables_and_triggers` passes from `handy_core/src-tauri`.

## 2. Prototype gallery in `profiles.rs`

- [x] 2.1 Replace the single-row `ProfileRow` / `all_profiles` with `PrototypeRow` / `all_prototypes` and rewrite `best_match` to score each prototype, reduce to each person's best prototype, and apply `T_MATCH` plus `MATCH_MARGIN` to the top two persons; verify unit tests show a person's second prototype never becomes the runner-up against their own best match, two persons within the margin stay unbound, and a below-threshold score stays unbound.
- [x] 2.2 Rewrite `enroll` for the gallery: blend into the nearest prototype at or above `T_ABSORB = 0.70` with the weight cap `MAX_WEIGHT = 50`, otherwise insert a prototype up to `MAX_PROTOTYPES = 4`, or replace the lowest-weight (oldest on tie) prototype when full; verify unit tests cover absorb, new-prototype creation, eviction of the least-weighted prototype, and weight capping.
- [x] 2.3 Make enrollment weight proportional to the cluster's usable speech duration and scope guess/confirm rules to prototypes: compute `(usable_speech_ms / 2000).clamp(1, 10)` as the confirmed weight; a guess writes only when the person has no `weight > 0` prototype, keeps one weight-0 seed, and updates existing tests covering a guess seed that is immediately matchable, re-guessing without accumulation, and a confirmed sample replacing the seed outright; verify these `profiles.rs` unit tests pass.
- [x] 2.4 Add `usable_speech_ms` summing `end_ms - start_ms` over the cluster's non-overlapping segments and pass it into `profiles::enroll` from both `enroll_binding` (`storage/clusters.rs`) and `enroll_meeting_bindings` (`voice/profiles.rs`); verify a named cluster with long non-overlapping speech stores a weight above 1, a cluster with only overlapping lines stores weight 1, and both call sites compile and pass their existing tests.

## 3. Integration verification

- [x] 3.1 Run `cargo check` and the affected `listen::voice::profiles`, `listen::storage`, and `listen::session::auto_names` tests from `handy_core/src-tauri`; verify the full set passes with no stale single-centroid assertions left.
- [x] 3.2 Run `bun run bindings:generate` from `handy_core/`; verify the generated `handy_core/src/bindings.ts` diff is empty (no command, event, or frontend change).

## Workflow follow-up

- Archive the change after the project's review requirements are satisfied.
