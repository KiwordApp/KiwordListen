# Design

## Context

See `proposal.md` - Why. The constraints that shape this design come from the
current implementation:

- Diarization is the far-side `WindowClusterer`
  ([window.rs](file:///c:/Documents/Myproject/opensource/Handy/.worktrees/speaker-recognition/handy_core/src-tauri/src/listen/voice/window.rs));
  it stores a per-cluster centroid internally (a `sum` of unit vectors) and
  keeps clusters through stop inside `Diarization`
  ([identity.rs](file:///c:/Documents/Myproject/opensource/Handy/.worktrees/speaker-recognition/handy_core/src-tauri/src/listen/voice/identity.rs#L149-L154)).
- `Cluster::bind` relabels only the rows of its own `cluster_key` through
  `sync_binding`, so a late name never reaches rows written under an earlier key
  ([clusters.rs](file:///c:/Documents/Myproject/opensource/Handy/.worktrees/speaker-recognition/handy_core/src-tauri/src/listen/storage/clusters.rs#L206-L212));
  `merge_keys` already relabels both keys' rows and redirects `merged_into`.
- `meeting_speakers.name_source` already allows `profile` and `retro` in its
  CHECK constraint but nothing writes them, and no table stores a voiceprint
  ([storage.rs](file:///c:/Documents/Myproject/opensource/Handy/.worktrees/speaker-recognition/handy_core/src-tauri/src/listen/storage.rs#L104-L116)).
- UIA auto-naming waits out `AUTO_NAME_WARMUP_MS = 180_000` and re-scores every
  `AUTO_NAME_TICK = 10s`
  ([session.rs](file:///c:/Documents/Myproject/opensource/Handy/.worktrees/speaker-recognition/handy_core/src-tauri/src/listen/session.rs#L79-L86)).
- `listen.db` is built from one `BASELINE_SCHEMA_SQL` with `IF NOT EXISTS` and has
  no migration path: a fresh file and an existing file take the same route.

## Goals / Non-Goals

**Goals:**

- A voice learned once keeps naming that person, in this meeting and in later
  ones, without waiting on UIA.
- Two clusters of the same person end up as one labeled speaker, with rows
  already on screen corrected.
- The change is additive to the schema and needs no new command, no frontend
  work and no database migration.

**Non-Goals:**

- No cloud or cross-device sync, no audio persistence (only a normalized vector).
- No per-line embedding store, and no re-diarization of finished meetings: retro
  works from the persisted cluster voiceprints.
- No consent UI, no "forget" commands, no people-level merge UI, and no tentative
  overlay label - all out of scope for this change.
- No changes to near/far capture or the ASR pipeline.

## Decisions

### D1. Cluster voiceprints live in a new table, not new columns

Add `meeting_speaker_centroids(meeting_id, cluster_key, model_id, centroid BLOB,
PRIMARY KEY (meeting_id, cluster_key))` to `BASELINE_SCHEMA_SQL`. `centroid` is
the unit-normalized `f32` little-endian vector; `model_id` is the bundled model
file name (`3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx`).

A new table keeps the existing "one baseline, `IF NOT EXISTS`, no migration"
convention intact - adding columns to `meeting_speakers` would not be applied to
an existing file and would silently break queries. Rows are written once at stop
for every cluster that has a centroid.

Alternative rejected: adding `centroid` / `model_id` columns to `meeting_speakers`
(the legacy design's route) - it forces a schema-version rebuild of `listen.db`,
which this change deliberately avoids.

### D2. `voice_profiles` is keyed by person and model, not by side

Add `voice_profiles(person_id, model_id, centroid BLOB, sample_count INTEGER,
updated_at INTEGER, PRIMARY KEY (person_id, model_id))`.

This deviates from legacy design D12, which put `side` in the key. A person's
voice does not change with the capture side - side is a capture artifact - so one
profile per person lets a mic-side enrollment match a loopback cluster and halves
the rows.

### D3. Enrollment is a weighted running centroid

Whenever a cluster is bound to a person, enroll its persisted voiceprint:
`new = (old * count + centroid) / (count + 1)`, with `count` capped at 50 so the
profile tracks long-term drift instead of being dominated by early audio. People
of `kind = 'shared'` (a room account has no single voice) are skipped.

Enrollment is triggered in two places, both already existing flows: on
`Cluster::bind` when the cluster's centroid is known, and as a sweep over
newly-persisted centroids at stop for clusters that are already bound.

Alternative rejected: recompute a profile from all past clusters on each change -
a full scan for no gain over a running mean.

### D4. Matching enforces a unique candidate with a margin

Score a cluster's voiceprint against every profile of the active `model_id` by
cosine similarity and accept only when the best profile is `>= T_match` and leads
the runner-up by `>= margin`. Start from the legacy parameters
`T_match = 0.60`, `margin = 0.05`, kept in one constants block next to the
existing naming thresholds.

This reuses the "unique candidate that clears the floor" rule the UIA decider
already uses instead of inventing a new one. Alternative rejected:
nearest-neighbour without a margin - two similar voices would flip-flop.

### D5. Profile matching is not gated by the UIA warm-up

A profile match does not depend on meeting software, so it runs from the first
cluster that has a voiceprint - on the existing live tick and in the final pass
at stop - reusing `AUTO_NAME_TICK` / the live-label path. No new scheduler.

### D6. Retro reuses the same scan; a wrong retro is corrected with existing commands

When a profile is created or updated (a cluster is named), one scan binds every
unbound cluster of the same `model_id` that clears the gate, writing
`name_source = 'retro'`. There is no separate pass record and no new undo
command: a retro binding the user disagrees with is corrected with the existing
`clear_meeting_speaker` (sets it back to `Speaker N` and locks it against
automatic naming) or by renaming it.

Alternative rejected: a `voice_retro_passes` table plus an undo command - a table
and a command for a case the existing clear/rename flow already covers.

### D7. Consolidation reuses the existing merge machinery

When a cluster's profile match equals the person already bound to another cluster
in the same meeting, merge the two with the existing `merge_keys`, which already
relabels every row under either key and redirects `merged_into`. Across meetings,
the same result comes from retro (D6): the profile binds each past cluster, and
the `resolved_listen_segments` view makes them all show the person's name.

Alternative rejected: a new cross-cluster merge path - `merge_keys` already does
the relabel and redirect work.

### D8. Timeliness is one tuning change plus profile priority

Lower `AUTO_NAME_WARMUP_MS` from 180s (the 10s tick and the final stop pass stay
as they are) and let profile matching run on the live tick (D5). Precedence
`manual > profile > uia` is enforced where bindings are written, so auto-naming
never overwrites a `manual` or `profile` binding. No event-driven naming
scheduler.

### D9. Expose one centroid accessor, mirroring the legacy clusterer

Add `WindowClusterer::centroid(key) -> Option<Vec<f32>>` (the legacy
`OnlineClusterer` already has `centroid()`
[cluster.rs](file:///c:/Documents/Myproject/opensource/Handy/.worktrees/speaker-recognition/handy_core/src-tauri/src/listen/voice/cluster.rs#L159-L164))
and `Diarization::centroid(side, key)` so stop-time code can read each resolved
cluster's voiceprint without new plumbing.

## Risks / Trade-offs

- [A wrong profile match names the wrong person] -> the margin + unique-candidate
  gate (D4), a visible `profile` name source, and the existing clear / rename
  flow keep it reversible.
- [Biometric privacy] -> on-device only and a normalized vector, never audio
  (D1/D2); no upload path exists.
- [Model swap invalidates the gallery] -> keying by `model_id` means no
  cross-model comparison; a new model simply enrolls fresh.
- [Retro scans many meetings] -> it runs once per naming and only over unbound
  clusters, through the existing `idx_segments_cluster` /
  `idx_meeting_speakers_person` indexes.
- [Old meetings have no voiceprint] -> they are simply not re-matched; the
  feature applies to meetings captured after this change.

## Migration Plan

1. Add the two tables to `BASELINE_SCHEMA_SQL`; existing databases pick them up
   through `IF NOT EXISTS` with no rebuild.
2. Backend in order: expose the centroid accessor (D9) -> persist centroids at
   stop (D1) -> profiles and enrollment (D2/D3) -> matching on the live tick and
   at stop (D4/D5) -> retro (D6) -> merge on match (D7) -> timeliness knobs and
   precedence (D8).
3. No command, event, or `src/bindings.ts` change is expected; verify by
   regenerating and confirming an empty diff.
4. Rollback: revert the build. The additive tables are ignored by an older binary
   and left in place.

## Open Questions

- The exact lowered `AUTO_NAME_WARMUP_MS` value - tune against the existing
  warm-up tests during implementation; it does not change the specs.
