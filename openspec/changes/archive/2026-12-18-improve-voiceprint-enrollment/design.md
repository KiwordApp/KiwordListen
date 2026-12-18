# Design

## Context

See `proposal.md` - Why. The constraints come from the shipped implementation:

- A cluster's voiceprint is persisted to `meeting_speaker_centroids` only by
  `profiles::save_meeting_centroids`, called at stop
  ([session.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/session.rs#L2330-L2338)).
- `enroll_binding` reads that table through `profiles::stored_centroid`, so it is
  a no-op while a meeting runs, and it only accepts the `manual` / `profile`
  sources ([clusters.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/storage/clusters.rs#L266-L278)).
- `profiles::enroll` folds a voiceprint in with weight = `sample_count` and
  always runs the retroactive pass
  ([profiles.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/voice/profiles.rs#L156-L195)).
- The naming tick already holds the live identity engine and reads
  `cluster_centroid` once per `AUTO_NAME_TICK`
  ([session.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/session.rs#L2110-L2124)).
- Automatic names reach `Cluster::bind(..., "uia", ...)`, and an already
  automatic cluster that keeps the same person is only re-scored, never re-bound
  ([naming.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/storage/naming.rs#L329-L345)).
- `confirm_meeting_speaker` flips `name_source` with a raw `UPDATE`, so it never
  reaches the enrollment path
  ([clusters.rs](file:///c:/Documents/Myproject/opensource/Handy/handy_core/src-tauri/src/listen/storage/clusters.rs#L183-L191)).

## Goals / Non-Goals

**Goals:**

- A naming made while a meeting records teaches the person's voice right away,
  using the cluster's live voiceprint.
- An unconfirmed automatic name still produces a usable profile, without
  weakening a profile a person has already confirmed.
- No schema change, no new command or event, and no frontend work.

**Non-Goals:**

- No new "reject the guess" / "forget this voice" command, and no people-level
  voice management UI.
- No consent flow, no upload, and no audio persistence (a normalized vector
  only, as before).
- No change to diarization, capture, or the UIA decision rules themselves.

## Decisions

### D1. Persist live cluster voiceprints so bind-time enrollment works

The naming tick already consults the engine; extend it to write each far
cluster's current centroid into `meeting_speaker_centroids` (the same upsert the
stop-time sweep uses) *before* profile matching and UIA naming run. Then the
existing `enroll_binding` finds a centroid at the moment of a naming, so a
`manual` (or `uia`) bind enrolls immediately - no new plumbing between the
command layer and the session.

A naming that lands before the first tick has persisted anything still falls
back to the stop-time sweep, exactly as today.

Alternative rejected: hand the live `SpeakerIdentity` to the commands
(`listen_rename_meeting_speaker` etc. take `State<SessionManager>`) and read the
centroid there. It is more immediate by at most one tick, but it changes command
signatures, regenerates `src/bindings.ts`, and couples the command layer to the
session internals.

Consequence: `retro_bind` now also sees the in-progress meeting's still-unbound
clusters. That is intended - a confirmed name consolidates the same person's
clusters as they appear - and is gated by the same match threshold and margin.

### D2. A guess enrolls only until the profile is confirmed, tracked by `sample_count`

Keep the column as-is and give it one meaning: `sample_count` is the number of
*confirmed* samples.

- Confirmed enrollment (typed name, accepted name, cross-meeting `profile`
  match): today's behavior - `centroid` folds in at weight `sample_count`, and
  `sample_count` grows toward [`MAX_SAMPLES`].
- Guess enrollment (UIA): writes the guess's voiceprint only while
  `sample_count == 0`, and leaves `sample_count` at 0.

That makes a guess-seeded profile immediately matchable (matching only reads the
vector) while a person's first naming replaces it outright and locks the profile
against further guess input. It is also idempotent: a cluster that is unbound
and re-guessed writes the same vector again instead of accumulating weight.

Alternative rejected: store a fractional per-sample weight (a new `voice_profiles`
column) for a literal "low weight" blend - it is a schema change on a table an
existing database already has, which this change avoids, and it re-introduces
accumulation when a cluster flaps between guessed and unnamed.

### D3. A guess never runs the retroactive pass

`enroll` currently always calls `retro_bind`. Run it only for a confirmed
enrollment, so a guess can seed a profile (usable for future matching) but never
relabels clusters that are already recorded - matching the spec's
"An unconfirmed guess does not backfill earlier meetings".

### D4. `uia` joins the enrollment whitelist; confirming reuses `Cluster::bind`

- `enroll_binding` accepts `manual`, `profile` (confirmed) and now `uia`
  (guess); `retro` still never enrolls, so the retroactive pass cannot recurse.
- `enroll_meeting_bindings` (the stop sweep) likewise covers `uia`, so a cluster
  named before its first live voiceprint existed is still learned at stop.
- `confirm_meeting_speaker` binds through `Cluster::bind(..., "manual", None)`
  instead of a raw `UPDATE`, which both flips the source and performs the
  confirmed enrollment the confirm button implies.

## Risks / Trade-offs

- [An early, still-evolving live voiceprint is enrolled] -> the centroid is
  upserted every tick (it converges) and the stop-time sweep overwrites it; the
  match gate (`T_MATCH` plus margin) is unchanged.
- [A wrong guess seeds a profile] -> the profile stays unconfirmed (`sample_count`
  = 0), the first confirmed naming replaces it, and it never backfills history.
- [Extra writes each naming tick] -> one upsert per far cluster per 10 s, in the
  same pass that already reads each centroid.
- [A pre-existing profile keeps its old meaning of `sample_count`] -> counts
  already ≥ 1 keep behaving as confirmed samples; only guess enrollment depends
  on the `== 0` state.

## Migration Plan

1. Ship as code only - no schema, command, event, or `src/bindings.ts` change;
   verify with `bun run bindings:generate` and an empty diff.
2. Backend order: enumerate a meeting's far clusters -> persist live centroids on
   the naming tick (D1) -> `enroll` confirmed/guess split (D2) and retro guard
   (D3) -> whitelist `uia` and reuse `Cluster::bind` on confirm (D4).
3. Rollback: revert the build. Live-written centroid rows are inert to an older
   binary, which still upserts the same table at stop.
