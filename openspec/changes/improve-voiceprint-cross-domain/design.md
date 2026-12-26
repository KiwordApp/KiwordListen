# Design

## Context

See `proposal.md` - Why. The current implementation and the constraints it
puts on the approach:

- One centroid per person and model lives in `voice_profiles`
  ([storage.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/storage.rs#L77-L90)).
  Enrollment blends a new centroid into it with weight
  `clamp(sample_count, 0, MAX_SAMPLES)` and normalizes
  ([profiles.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/voice/profiles.rs#L34-L43));
  `sample_count = 0` marks an unconfirmed guess seed
  ([profiles.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/voice/profiles.rs#L179-L237)).
- Matching accepts one profile that clears `T_MATCH = 0.60` and leads the
  runner-up by `MATCH_MARGIN = 0.05`
  ([profiles.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/voice/profiles.rs#L17-L18), [profiles.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/voice/profiles.rs#L47-L63)).
- Enrollment happens from `Cluster::bind` via `enroll_binding` (live naming,
  profile match, UIA guess) and once more at stop through
  `enroll_meeting_bindings`
  ([clusters.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/storage/clusters.rs#L377-L385), [session.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/session.rs#L2523-L2536)).
- Every persisted cluster voiceprint is a far-side cluster centroid; no
  capture-device or meeting-app metadata reaches the database, so a domain
  key cannot be derived from stored data.
- `listen.db` is built from one `BASELINE_SCHEMA_SQL` with `IF NOT EXISTS` and
  has no migration path; fresh and existing files take the same route.

## Goals / Non-Goals

**Goals:**

- One person can hold several acoustically distinct voiceprints so a device or
  occasion change does not blur or lose their profile.
- Enrollment quality reflects how much usable speech the cluster actually has.
- Matching stays a single-winner gate at the person level.
- Additive schema only; no new command, event, or frontend work.

**Non-Goals:**

- No score normalization, cohort calibration, or threshold retuning.
- No weak-binding "maybe this person" tier, no negative feedback from user
  corrections, no guided enrollment.
- No near-side voiceprinting, no embedding-model change, no device/app
  metadata capture.

## Decisions

### D1. A bounded prototype gallery per person and model

Replace the single-row `voice_profiles` persistence with an additive
`voice_profile_prototypes` table:

```sql
CREATE TABLE IF NOT EXISTS voice_profile_prototypes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    weight INTEGER NOT NULL CHECK (weight >= 0),
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_voice_profile_prototypes_person
    ON voice_profile_prototypes(person_id, model_id);
```

`weight` is accumulated confirmed quality weight; `0` means an unconfirmed
guess seed (the old `sample_count = 0` meaning). The old `voice_profiles`
definition is removed from the baseline and its rows are ignored - a clean
upgrade, matching the existing no-migration convention. Existing learned
profiles are simply re-learned on the next confirmed naming or guess.

Alternative rejected: keeping `voice_profiles` and adding a `prototype` column
to its primary key - SQLite cannot alter a primary key in place, and a
migration path would break the single-baseline convention. Alternative
rejected: seeding the new table from the old one on open - a one-time migration
for pre-release data, not worth the extra open-time branch.

### D2. Matching takes each person's best prototype, then the existing gate

Score the cluster against every prototype of the active model, keep each
person's highest prototype score, and apply `T_MATCH` / `MATCH_MARGIN` to the
top two *persons*. A person's second prototype never becomes the runner-up
against their own best one.

Alternative rejected: scoring prototypes independently - a person's own second
prototype would often sit inside the margin and veto their correct match.
Alternative rejected: averaging a person's prototypes into one score - that
reintroduces exactly the cross-condition blurring this change removes.

### D3. Enrollment joins the nearest prototype or starts a new one

A confirmed enrollment computes the nearest prototype of that person by cosine:

- Within `T_ABSORB = 0.70` of an existing prototype, blend into it with the
  weighted running mean, capping accumulated weight at `MAX_WEIGHT = 50`.
- Otherwise add a new prototype while the person holds fewer than
  `MAX_PROTOTYPES = 4`.
- With a full gallery, replace the prototype with the lowest weight (oldest
  `updated_at` on a tie) with the new sample, so the newest condition stays
  representable instead of being blended into an unrelated one.

`T_ABSORB` sits above `T_MATCH`: a sample close enough to bind the person in
another meeting belongs to that condition, while a cross-device sample that
merely identifies the person as a new *prototype* instead of dragging the old
one toward another channel.

Alternative rejected: always blending into the nearest prototype regardless of
score - a headset voiceprint would smear the laptop-mic prototype until
neither matches well. Alternative rejected: keeping the gallery unbounded - more
prototypes raise false-accept chance and row count without bound.

### D4. Enrollment weight comes from usable speech duration

`profiles::enroll` takes the cluster's usable speech duration, computed from
what is already stored: non-overlapping segments of the cluster
(`SUM(end_ms - start_ms) WHERE is_overlapping = 0`, merged keys already
relabelled by `merge_keys`). The enrollment weight is
`(duration_ms / 2000).clamp(1, 10)`: a long clean cluster contributes up to ten
weight units, a short or mostly overlapping one contributes one.

`enroll_binding` and `enroll_meeting_bindings` both read this duration in the
same transaction as the enrollment, so no new column or plumbing through the
diarization engine is needed.

Alternative rejected: persisting window counts in `meeting_speaker_centroids` -
an alteration to an existing table (no migration) plus plumbing through
`Diarization`. Alternative rejected: skipping clusters below a duration floor -
it would break the "a naming enrolls during the live meeting" behavior for an
early naming and drop data the user explicitly confirmed.

### D5. Guess and confirmation semantics are scoped to prototypes

- A guess enrollment writes only when the person has no confirmed prototype
  (`weight > 0`); it overwrites one existing weight-0 seed or inserts one,
  never adding a second. Re-guessing keeps zero weight and moves nothing.
- A confirmed enrollment on a guess-seeded profile replaces that seed outright
  (no averaging with the unconfirmed vector) and sets its weight from the new
  sample.
- `retro_bind` behavior is unchanged: only confirmed enrollments trigger it.

### D6. Existing flows stay untouched

The live tick (`auto_names::bind_profile_matches`), the stop sweep, retro,
merge, and UIA naming call the same `match_profile` / `enroll` entry points and
need no logic change beyond passing the usable speech duration into `enroll`.

## Risks / Trade-offs

- [Multiple prototypes raise false-accept chance] -> the gallery is capped at
  four and the margin is evaluated between persons; `T_MATCH` stays at 0.60
  until shadow logs show a calibrated alternative is needed.
- [Existing single-centroid profiles are dropped] -> clean upgrade; the voice
  re-learns on the next confirmed naming or UIA guess, and nothing else reads
  `voice_profiles`.
- [A misnamed cluster adds a wrong prototype] -> a confirmed sample only
  absorbs within `T_ABSORB`; unrelated voices start a new prototype, and a
  full gallery evicts the least-weighted one. Existing rename/clear flows
  remain the correction path.
- [A cluster named mid-meeting is enrolled live and again at the stop sweep]
  -> existing behavior; the weight cap bounds repeated input and the duplicate
  vector points the same way.
- [A voice hovering between two conditions could thrash the gallery] ->
  prototypes accumulate weight, so a frequently returning condition survives
  an eviction and a rare one re-learns with one naming.

## Migration Plan

1. Add `voice_profile_prototypes` to `BASELINE_SCHEMA_SQL`, drop the
   `voice_profiles` definition, and update the schema table-list test.
2. Backend order: prototype row type + `all_prototypes` / person-level
   `best_match` (D1/D2) -> nearest-prototype enrollment, absorb threshold and
   eviction (D3) -> usable-speech weight and guess/confirmed split (D4/D5) ->
   pass the duration from `enroll_binding` and `enroll_meeting_bindings`
   (D6).
3. Update the synthetic profile tests (and the live-enrollment fixtures) for
   the new `enroll` signature and prototype assertions; run
   `cargo test listen::voice::profiles`, the `listen::storage` tests, and
   `cargo check` from `handy_core/src-tauri`.
4. No command, event, or `src/bindings.ts` change is expected; verify by
   regenerating and confirming an empty diff.
5. Rollback: revert the build. The additive table is ignored by an older
   binary and left in place.

## Open Questions

- The initial values `T_ABSORB = 0.70`, `MAX_PROTOTYPES = 4`, and the
  `2 s` / `10` speech-weight unit are starting points; calibrate them against
  shadow logs and replay fixtures. Tuning them does not change the specs.
