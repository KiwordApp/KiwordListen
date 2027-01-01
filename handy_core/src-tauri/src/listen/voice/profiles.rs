// Cross-meeting voice profiles: a small bounded gallery of learned voiceprints
// per person and model. The stored centroids are always unit-normalized, so a
// plain dot product is the cosine; audio is never persisted, only these vectors
// (design D1/D2, spec listen-speaker-identity "Voice profiles persisted per
// person and model").

use crate::listen::voice::embedding::cosine_similarity;
use rusqlite::OptionalExtension;

/// The bundled embedding model. `model_id` keys every stored voiceprint, so a
/// swapped model simply enrolls a fresh gallery instead of comparing across
/// incompatible embeddings (design D1).
pub(crate) const PROFILE_MODEL_ID: &str =
    "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";

/// Match gate: the best person's best prototype must reach this cosine and
/// lead the runner-up person by `MATCH_MARGIN`, so two similar voices never
/// flip-flop (design D2).
pub(crate) const T_MATCH: f32 = 0.60;
pub(crate) const MATCH_MARGIN: f32 = 0.05;

/// A confirmed sample is absorbed by an existing prototype when its cosine is
/// at or above this; a sample further away starts its own prototype so another
/// capture condition does not smear an existing voiceprint (design D3).
pub(crate) const T_ABSORB: f32 = 0.70;

/// Enrollment caps a prototype's accumulated weight so it tracks long-term
/// drift instead of being dominated by early audio (design D3).
pub(crate) const MAX_WEIGHT: i64 = 50;

/// A person holds at most this many prototypes; a full gallery evicts its
/// least-weighted prototype for a new condition (design D1/D3).
pub(crate) const MAX_PROTOTYPES: usize = 4;

/// One stored prototype, ready to score against a candidate centroid.
#[derive(Clone, Debug)]
pub(crate) struct PrototypeRow {
    pub id: i64,
    pub person_id: i64,
    pub centroid: Vec<f32>,
    pub weight: i64,
    pub updated_at: i64,
}

fn prototype_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PrototypeRow> {
    let bytes: Vec<u8> = row.get(2)?;
    Ok(PrototypeRow {
        id: row.get(0)?,
        person_id: row.get(1)?,
        centroid: decode_centroid(&bytes),
        weight: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

/// Fold a new voiceprint into a prototype: a running mean weighted by the
/// prototype's accumulated weight and the new sample's weight, capped at
/// [`MAX_WEIGHT`].
pub(crate) fn blend(old: &[f32], weight: i64, centroid: &[f32], sample_weight: i64) -> Vec<f32> {
    let weight = weight.clamp(0, MAX_WEIGHT) as f32;
    let sample_weight = sample_weight.max(1) as f32;
    let next = unit_normalized(centroid);
    let mixed: Vec<f32> = old
        .iter()
        .zip(&next)
        .map(|(previous, value)| {
            (previous * weight + value * sample_weight) / (weight + sample_weight)
        })
        .collect();
    unit_normalized(&mixed)
}

/// The best prototype of the one person that clears the gate, or `None` when no
/// person reaches [`T_MATCH`] or the top two persons are within [`MATCH_MARGIN`]
/// (design D2). Each person is scored by their best prototype, so a second
/// prototype of the leader never becomes their own runner-up.
pub(crate) fn best_match<'a>(
    prototypes: &'a [PrototypeRow],
    centroid: &[f32],
) -> Option<&'a PrototypeRow> {
    let mut best: Option<(&PrototypeRow, f32)> = None;
    let mut runner_up = f32::MIN;
    for prototype in prototypes {
        let score = cosine_similarity(&prototype.centroid, centroid);
        match best {
            Some((top, top_score)) if top.person_id == prototype.person_id => {
                if score > top_score {
                    best = Some((prototype, score));
                }
            }
            Some((_, top_score)) if score > top_score => {
                runner_up = runner_up.max(top_score);
                best = Some((prototype, score));
            }
            Some(_) => runner_up = runner_up.max(score),
            None => best = Some((prototype, score)),
        }
    }
    let (prototype, score) = best?;
    (score >= T_MATCH && score - runner_up >= MATCH_MARGIN).then_some(prototype)
}

/// Scale a vector to unit length so later comparisons are plain cosine. A zero
/// vector has no direction; it is returned unchanged (callers treat it as no
/// voiceprint).
pub(crate) fn unit_normalized(vector: &[f32]) -> Vec<f32> {
    let norm: f32 = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        return vector.to_vec();
    }
    vector.iter().map(|x| x / norm).collect()
}

/// Serialize a centroid as unit-normalized `f32` little-endian bytes (design D1).
pub(crate) fn encode_centroid(vector: &[f32]) -> Vec<u8> {
    unit_normalized(vector)
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect()
}

/// Read back a centroid written by [`encode_centroid`]. A trailing partial word
/// is ignored.
pub(crate) fn decode_centroid(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

/// Persist each cluster's voiceprint for `meeting`, replacing any row already
/// stored for the same key (design D1). Called once at stop for the surviving
/// clusters, so later meetings can match and retro-associate them.
pub(crate) fn save_meeting_centroids(
    conn: &rusqlite::Connection,
    meeting: i64,
    centroids: &[(String, Vec<f32>)],
) -> anyhow::Result<()> {
    let mut stmt = conn.prepare(
        "INSERT INTO meeting_speaker_centroids (meeting_id, cluster_key, model_id, centroid)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(meeting_id, cluster_key)
         DO UPDATE SET model_id=excluded.model_id, centroid=excluded.centroid",
    )?;
    for (key, centroid) in centroids {
        stmt.execute(rusqlite::params![meeting, key, PROFILE_MODEL_ID, encode_centroid(centroid)])?;
    }
    Ok(())
}

/// The meeting's persisted cluster voiceprints of the active model, ordered by
/// key (the read side of [`save_meeting_centroids`]).
pub(crate) fn meeting_centroids(
    conn: &rusqlite::Connection,
    meeting: i64,
) -> anyhow::Result<Vec<(String, Vec<f32>)>> {
    let mut stmt = conn.prepare(
        "SELECT cluster_key, centroid FROM meeting_speaker_centroids
         WHERE meeting_id=?1 AND model_id=?2 ORDER BY cluster_key",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![meeting, PROFILE_MODEL_ID], |row| {
            let key: String = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            Ok((key, decode_centroid(&bytes)))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The stored voiceprint of one meeting cluster, or `None` before the meeting's
/// voiceprints are persisted at stop.
pub(crate) fn stored_centroid(
    conn: &rusqlite::Connection,
    meeting: i64,
    key: &str,
) -> anyhow::Result<Option<Vec<f32>>> {
    Ok(conn
        .query_row(
            "SELECT centroid FROM meeting_speaker_centroids
             WHERE meeting_id=?1 AND cluster_key=?2 AND model_id=?3",
            rusqlite::params![meeting, key, PROFILE_MODEL_ID],
            |row| {
                let bytes: Vec<u8> = row.get(0)?;
                Ok(decode_centroid(&bytes))
            },
        )
        .optional()?)
}

/// Whether an enrollment is a name a person confirmed or only an automatic
/// (UIA) guess: a guess seeds a profile at low weight so the voice is matchable
/// right away without being trusted as a confirmed sample (design D2).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Enrollment {
    Confirmed,
    Guess,
}

impl Enrollment {
    /// `uia` is the only automatic source; every other enrollment is confirmed.
    pub(crate) fn from_source(source: &str) -> Self {
        if source == "uia" {
            Self::Guess
        } else {
            Self::Confirmed
        }
    }
}

/// The confirmed weight of a cluster from its usable speech duration: each two
/// seconds of clean speech adds one unit, clamped to `[1, 10]` (design D4).
fn confirmed_weight(usable_speech_ms: i64) -> i64 {
    (usable_speech_ms / 2000).clamp(1, 10)
}

/// One person's prototypes of the active model, oldest row first.
fn person_prototypes(conn: &rusqlite::Connection, person: i64) -> anyhow::Result<Vec<PrototypeRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, person_id, centroid, weight, updated_at
         FROM voice_profile_prototypes
         WHERE person_id = ?1 AND model_id = ?2
         ORDER BY id",
    )?;
    let rows = stmt
        .query_map(rusqlite::params![person, PROFILE_MODEL_ID], prototype_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Fold a cluster's voiceprint into `person`'s gallery of the active model
/// (design D2/D3/D4/D5). A confirmed sample replaces a guess seed outright,
/// blends into the nearest prototype at or above [`T_ABSORB`], or starts a new
/// prototype (evicting the least-weighted one when the gallery is full); a
/// guess only writes a zero-weight seed while the person holds no confirmed
/// prototype. People of `kind = 'shared'` (a room account) have no single voice
/// and are skipped.
pub(crate) fn enroll(
    conn: &rusqlite::Connection,
    person: i64,
    centroid: &[f32],
    kind: Enrollment,
    usable_speech_ms: i64,
) -> anyhow::Result<()> {
    let shared: bool =
        conn.query_row("SELECT kind = 'shared' FROM people WHERE id = ?1", [person], |row| row.get(0))?;
    if shared {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp_millis();
    let prototypes = person_prototypes(conn, person)?;
    match kind {
        Enrollment::Guess => {
            // A guess never adds to or moves a profile with a confirmed prototype.
            if prototypes.iter().any(|prototype| prototype.weight > 0) {
                return Ok(());
            }
            // Keep at most one zero-weight seed: overwrite it instead of adding a
            // second, and re-guessing never accumulates weight (design D5).
            if let Some(seed) = prototypes.first() {
                conn.execute(
                    "UPDATE voice_profile_prototypes SET centroid = ?2, updated_at = ?3 WHERE id = ?1",
                    rusqlite::params![seed.id, encode_centroid(centroid), now],
                )?;
            } else {
                conn.execute(
                    "INSERT INTO voice_profile_prototypes (person_id, model_id, centroid, weight, updated_at, uuid)
                     VALUES (?1, ?2, ?3, 0, ?4, ?5)",
                    rusqlite::params![
                        person,
                        PROFILE_MODEL_ID,
                        encode_centroid(centroid),
                        now,
                        uuid::Uuid::new_v4().to_string()
                    ],
                )?;
            }
            Ok(())
        }
        Enrollment::Confirmed => {
            let weight = confirmed_weight(usable_speech_ms);
            // A confirmed name takes over a guess-seeded prototype outright.
            if let Some(seed) = prototypes.iter().find(|prototype| prototype.weight == 0) {
                conn.execute(
                    "UPDATE voice_profile_prototypes
                     SET centroid = ?2, weight = ?3, updated_at = ?4 WHERE id = ?1",
                    rusqlite::params![seed.id, encode_centroid(centroid), weight, now],
                )?;
            } else {
                let nearest = prototypes
                    .iter()
                    .map(|prototype| (prototype, cosine_similarity(&prototype.centroid, centroid)))
                    .max_by(|a, b| a.1.total_cmp(&b.1));
                match nearest {
                    Some((prototype, score)) if score >= T_ABSORB => {
                        let blended = blend(&prototype.centroid, prototype.weight, centroid, weight);
                        let next_weight = (prototype.weight + weight).min(MAX_WEIGHT);
                        conn.execute(
                            "UPDATE voice_profile_prototypes
                             SET centroid = ?2, weight = ?3, updated_at = ?4 WHERE id = ?1",
                            rusqlite::params![prototype.id, encode_centroid(&blended), next_weight, now],
                        )?;
                    }
                    Some(_) if prototypes.len() >= MAX_PROTOTYPES => {
                        let victim = prototypes
                            .iter()
                            .min_by_key(|prototype| (prototype.weight, prototype.updated_at, prototype.id))
                            .expect("non-empty gallery");
                        conn.execute(
                            "UPDATE voice_profile_prototypes
                             SET centroid = ?2, weight = ?3, updated_at = ?4 WHERE id = ?1",
                            rusqlite::params![victim.id, encode_centroid(centroid), weight, now],
                        )?;
                    }
                    _ => {
                        conn.execute(
                            "INSERT INTO voice_profile_prototypes
                             (person_id, model_id, centroid, weight, updated_at, uuid)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                            rusqlite::params![
                                person,
                                PROFILE_MODEL_ID,
                                encode_centroid(centroid),
                                weight,
                                now,
                                uuid::Uuid::new_v4().to_string()
                            ],
                        )?;
                    }
                }
            }
            // Only a confirmed name changes a gallery, so recorded clusters this
            // voice matches are named retroactively (design D5/D6). A guess never
            // backfills.
            crate::listen::storage::retro_bind(conn)?;
            Ok(())
        }
    }
}

/// Every stored prototype of the active model, ready to score (design D2).
pub(crate) fn all_prototypes(conn: &rusqlite::Connection) -> anyhow::Result<Vec<PrototypeRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, person_id, centroid, weight, updated_at
         FROM voice_profile_prototypes
         WHERE model_id = ?1
         ORDER BY id",
    )?;
    let rows = stmt
        .query_map([PROFILE_MODEL_ID], prototype_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The one person whose best prototype clears the gate for `centroid`, or
/// `None` when no person is close enough (design D2).
pub(crate) fn match_profile(
    conn: &rusqlite::Connection,
    centroid: &[f32],
) -> anyhow::Result<Option<i64>> {
    Ok(best_match(&all_prototypes(conn)?, centroid).map(|prototype| prototype.person_id))
}

/// Non-overlapping speech duration of one meeting cluster in milliseconds
/// (design D4). Merged keys are already relabelled by `merge_keys`.
pub(crate) fn usable_speech_ms(
    conn: &rusqlite::Connection,
    meeting: i64,
    key: &str,
) -> anyhow::Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(end_ms - start_ms), 0) FROM segments
         WHERE meeting_id = ?1 AND cluster_key = ?2 AND is_overlapping = 0",
        rusqlite::params![meeting, key],
        |row| row.get(0),
    )?)
}

/// Enroll every cluster of `meeting` bound by a user, a profile match, or an
/// automatic guess, once its voiceprint is persisted (design D2/D3/D4). Runs at
/// stop, so clusters named during the meeting (before their centroid existed)
/// join their person's gallery: a `manual` or `profile` binding as a confirmed
/// sample weighted by its usable speech, an automatic (`uia`) one as a
/// zero-weight guess.
pub(crate) fn enroll_meeting_bindings(conn: &rusqlite::Connection, meeting: i64) -> anyhow::Result<()> {
    let rows: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT speaker_id, cluster_key, name_source FROM meeting_speakers
             WHERE meeting_id = ?1 AND speaker_id IS NOT NULL AND merged_into IS NULL
               AND name_source IN ('manual', 'profile', 'uia')",
        )?;
        let rows = stmt
            .query_map([meeting], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    for (person, key, source) in rows {
        if let Some(centroid) = stored_centroid(conn, meeting, &key)? {
            let duration = usable_speech_ms(conn, meeting, &key)?;
            enroll(conn, person, &centroid, Enrollment::from_source(&source), duration)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centroid_round_trip_preserves_a_unit_vector() {
        let unit = unit_normalized(&[3.0, 0.0, 4.0]);
        assert!((unit[0] - 0.6).abs() < 1e-6 && (unit[2] - 0.8).abs() < 1e-6);
        let decoded = decode_centroid(&encode_centroid(&unit));
        assert_eq!(decoded.len(), unit.len());
        for (a, b) in decoded.iter().zip(&unit) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn encode_normalizes_a_non_unit_input() {
        let decoded = decode_centroid(&encode_centroid(&[10.0, 0.0, 0.0]));
        assert!((decoded[0] - 1.0).abs() < 1e-6);
        let norm = decoded.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn zero_vector_is_left_alone() {
        assert_eq!(unit_normalized(&[0.0, 0.0]), vec![0.0, 0.0]);
        assert_eq!(decode_centroid(&encode_centroid(&[0.0; 4])), vec![0.0; 4]);
    }

    fn prototype(id: i64, person_id: i64, centroid: &[f32]) -> PrototypeRow {
        PrototypeRow { id, person_id, centroid: unit_normalized(centroid), weight: 1, updated_at: 0 }
    }

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn blend_weights_the_existing_prototype_and_caps_the_weight() {
        // One unit each way: orthogonal vectors average to 45 degrees.
        let blended = blend(&[1.0, 0.0], 1, &[0.0, 1.0], 1);
        assert!((blended[0] - blended[1]).abs() < 1e-6);
        // A fresh prototype takes the new voice outright.
        assert_eq!(blend(&[1.0, 0.0], 0, &[1.0, 0.0], 1), vec![1.0, 0.0]);
        // Past the cap the accumulated weight stops growing: the same input
        // keeps the same step.
        let at_cap = blend(&[1.0, 0.0], MAX_WEIGHT, &[0.0, 1.0], 1);
        let past_cap = blend(&[1.0, 0.0], MAX_WEIGHT + 10, &[0.0, 1.0], 1);
        assert_eq!(at_cap, past_cap);
        // The result is unit length at every weight.
        let norm = at_cap.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
        // A heavier sample moves the vector further than a light one.
        let heavy = blend(&[1.0, 0.0], 1, &[0.0, 1.0], 10);
        assert!(heavy[1] > blended[1]);
    }

    #[test]
    fn best_match_needs_a_threshold_a_margin_and_one_score_per_person() {
        let john = prototype(1, 1, &[1.0, 0.0, 0.0]);
        let solo = [john.clone()];
        let clear = best_match(&solo, &[0.97, 0.24, 0.0]).expect("one strong prototype");
        assert_eq!(clear.person_id, 1);

        // Below the threshold: nothing is confident enough.
        assert!(best_match(&solo, &[0.3, 0.95, 0.0]).is_none());

        // Two persons inside the margin: too close to call.
        let ana = prototype(2, 2, &[0.98, 0.2, 0.0]);
        let pair = [john.clone(), ana];
        assert!(best_match(&pair, &[1.0, 0.0, 0.0]).is_none());

        // A clear leader over a weaker runner-up still binds.
        let weak = prototype(3, 3, &[0.2, 0.98, 0.0]);
        let contest = [john.clone(), weak.clone()];
        let win = best_match(&contest, &[1.0, 0.0, 0.0]).expect("leader clears the margin");
        assert_eq!(win.person_id, 1);

        // A person's own second prototype never becomes the runner-up against
        // their best match: John's near-duplicate would otherwise veto him.
        let john_second = prototype(4, 1, &[0.99, 0.14, 0.0]);
        let same_person = [john, john_second, weak];
        let matched = best_match(&same_person, &[1.0, 0.0, 0.0]).expect("one person wins");
        assert_eq!(matched.person_id, 1);
    }

    /// A storage-backed fixture: a fresh database with one meeting.
    fn storage() -> (tempfile::TempDir, crate::listen::storage::StorageManager) {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::listen::storage::StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        (dir, storage)
    }

    #[test]
    fn enroll_absorbs_a_close_sample_and_caps_the_weight() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let room = storage.ensure_speaker("Room 3").unwrap();
        let conn = storage.conn();
        conn.execute("UPDATE people SET kind='shared' WHERE id=?1", [room]).unwrap();

        // Four seconds of clean speech weigh two units.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed, 4000).unwrap();
        let seeded = all_prototypes(&conn).unwrap();
        assert_eq!((seeded.len(), seeded[0].person_id, seeded[0].weight), (1, john, 2));

        // A close voice (cosine 0.98) blends into the same prototype and adds weight.
        enroll(&conn, john, &[0.98, 0.2], Enrollment::Confirmed, 4000).unwrap();
        let absorbed = all_prototypes(&conn).unwrap();
        assert_eq!(absorbed.len(), 1);
        assert_eq!(absorbed[0].weight, 4);
        let expected = blend(&unit_normalized(&[1.0, 0.0]), 2, &[0.98, 0.2], 2);
        assert!(close(&absorbed[0].centroid, &expected));

        // The accumulated weight stops at the cap instead of growing forever.
        for _ in 0..100 {
            enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed, 20000).unwrap();
        }
        let capped = all_prototypes(&conn).unwrap();
        assert_eq!(capped.len(), 1);
        assert_eq!(capped[0].weight, MAX_WEIGHT);

        // A shared account has no single voice: it never gets a prototype.
        enroll(&conn, room, &[1.0, 0.0], Enrollment::Confirmed, 4000).unwrap();
        assert_eq!(all_prototypes(&conn).unwrap().len(), 1);
    }

    #[test]
    fn a_far_sample_starts_a_new_prototype() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let conn = storage.conn();

        // Orthogonal voices (cosine 0 < T_ABSORB) stay separate prototypes.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed, 0).unwrap();
        enroll(&conn, john, &[0.0, 1.0], Enrollment::Confirmed, 0).unwrap();
        let stored = all_prototypes(&conn).unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!((stored[0].person_id, stored[0].weight), (john, 1));
        assert_eq!((stored[1].person_id, stored[1].weight), (john, 1));
        assert!(close(&stored[0].centroid, &unit_normalized(&[1.0, 0.0])));
        assert!(close(&stored[1].centroid, &unit_normalized(&[0.0, 1.0])));
    }

    #[test]
    fn a_full_gallery_evicts_the_least_weighted_prototype() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let conn = storage.conn();

        // Four orthogonal conditions fill the gallery: weights 1, 5, 3, 4.
        let directions = [
            ([1.0, 0.0, 0.0, 0.0, 0.0], 0),
            ([0.0, 1.0, 0.0, 0.0, 0.0], 10000),
            ([0.0, 0.0, 1.0, 0.0, 0.0], 6000),
            ([0.0, 0.0, 0.0, 1.0, 0.0], 8000),
        ];
        for (direction, duration) in &directions {
            enroll(&conn, john, direction, Enrollment::Confirmed, *duration).unwrap();
        }
        assert_eq!(all_prototypes(&conn).unwrap().len(), MAX_PROTOTYPES);

        // A fifth condition replaces the weight-1 prototype.
        let newcomer = [0.0, 0.0, 0.0, 0.0, 1.0];
        enroll(&conn, john, &newcomer, Enrollment::Confirmed, 4000).unwrap();
        let stored = all_prototypes(&conn).unwrap();
        assert_eq!(stored.len(), MAX_PROTOTYPES);
        let mut weights: Vec<i64> = stored.iter().map(|prototype| prototype.weight).collect();
        weights.sort_unstable();
        assert_eq!(weights, vec![2, 3, 4, 5]);
        assert!(stored.iter().any(|prototype| close(&prototype.centroid, &unit_normalized(&newcomer))));
        assert!(!stored
            .iter()
            .any(|prototype| close(&prototype.centroid, &unit_normalized(&directions[0].0))));
    }

    #[test]
    fn a_full_gallery_evicts_the_oldest_of_equal_weights() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let conn = storage.conn();

        for index in 0..MAX_PROTOTYPES {
            let mut direction = vec![0.0; 5];
            direction[index] = 1.0;
            enroll(&conn, john, &direction, Enrollment::Confirmed, 0).unwrap();
        }
        // All weigh one; make the second-oldest timestamp land on the second
        // prototype so it is the one evicted on the tie.
        let stored = all_prototypes(&conn).unwrap();
        for (prototype, updated_at) in stored.iter().zip([200i64, 100, 300, 400]) {
            conn.execute(
                "UPDATE voice_profile_prototypes SET updated_at = ?2 WHERE id = ?1",
                rusqlite::params![prototype.id, updated_at],
            )
            .unwrap();
        }

        let newcomer = [0.0, 0.0, 0.0, 0.0, 1.0];
        enroll(&conn, john, &newcomer, Enrollment::Confirmed, 0).unwrap();
        let after = all_prototypes(&conn).unwrap();
        assert_eq!(after.len(), MAX_PROTOTYPES);
        assert!(after.iter().any(|prototype| close(&prototype.centroid, &unit_normalized(&newcomer))));
        let evicted = unit_normalized(&[0.0, 1.0, 0.0, 0.0, 0.0]);
        assert!(!after.iter().any(|prototype| close(&prototype.centroid, &evicted)));
    }

    #[test]
    fn a_guess_seeds_a_profile_and_never_moves_a_confirmed_one() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let conn = storage.conn();

        // A guess seeds an unconfirmed prototype: matchable, but weighing zero.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Guess, 20000).unwrap();
        let seeded = all_prototypes(&conn).unwrap();
        assert_eq!((seeded.len(), seeded[0].person_id, seeded[0].weight), (1, john, 0));
        assert_eq!(match_profile(&conn, &[1.0, 0.0]).unwrap(), Some(john));

        // Re-guessing keeps one zero-weight seed and never blends weights in.
        enroll(&conn, john, &[0.0, 1.0], Enrollment::Guess, 20000).unwrap();
        let reguessed = all_prototypes(&conn).unwrap();
        assert_eq!((reguessed.len(), reguessed[0].weight), (1, 0));
        assert!(close(&reguessed[0].centroid, &unit_normalized(&[0.0, 1.0])));

        // A confirmed name takes the seed over outright and locks it against guesses.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed, 4000).unwrap();
        let confirmed = all_prototypes(&conn).unwrap();
        assert_eq!((confirmed.len(), confirmed[0].weight), (1, 2));
        assert!(close(&confirmed[0].centroid, &unit_normalized(&[1.0, 0.0])));
        enroll(&conn, john, &[0.0, 1.0], Enrollment::Guess, 20000).unwrap();
        let after = all_prototypes(&conn).unwrap();
        assert_eq!((after.len(), after[0].weight), (1, 2));
        assert!(close(&after[0].centroid, &unit_normalized(&[1.0, 0.0])));
    }

    #[test]
    fn naming_a_bound_cluster_enrolls_its_stored_voiceprint() {
        use crate::listen::storage::Cluster;

        let (_dir, storage) = storage();
        let meeting = storage.create_active_meeting("meeting", "enroll", 0).unwrap();
        storage.transaction(|tx| Cluster::ensure(tx, meeting, "s0", 1).map(|_| ())).unwrap();
        let voice = unit_normalized(&[0.6, 0.8]);
        save_meeting_centroids(&storage.conn(), meeting, &[("s0".into(), voice.clone())]).unwrap();

        storage.rename_meeting_speaker(meeting, "s0", "John Chen", None, None).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let stored = all_prototypes(&storage.conn()).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].person_id, stored[0].weight), (john, 1));
        for (a, b) in stored[0].centroid.iter().zip(&voice) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn naming_a_person_backfills_earlier_unbound_clusters_by_retro() {
        use crate::listen::storage::Cluster;

        let (_dir, storage) = storage();
        let earlier = storage.create_active_meeting("meeting", "earlier", 0).unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, earlier, "s0", 1)?;
                Cluster::ensure(tx, earlier, "s1", 2)?;
                Ok(())
            })
            .unwrap();
        // s1 is already named: the retro pass must leave that binding unchanged.
        let dana = storage.ensure_speaker("Dana").unwrap();
        storage
            .transaction(|tx| Cluster::bind(tx, earlier, "s1", dana, "manual", None))
            .unwrap();
        let john_voice = unit_normalized(&[0.6, 0.8]);
        let dana_voice = unit_normalized(&[0.8, -0.6]);
        save_meeting_centroids(
            &storage.conn(),
            earlier,
            &[("s0".into(), john_voice.clone()), ("s1".into(), dana_voice)],
        )
        .unwrap();

        // Naming John in a later meeting enrolls his voice, which retro-binds the
        // earlier unbound cluster (design D6).
        let john = storage.ensure_speaker("John Chen").unwrap();
        enroll(&storage.conn(), john, &john_voice, Enrollment::Confirmed, 0).unwrap();

        let s0 = storage.meeting_speaker(earlier, "s0").unwrap();
        assert_eq!(
            (s0.speaker_id, s0.name_source.as_deref(), s0.display_name.as_str()),
            (Some(john), Some("retro"), "John Chen")
        );
        let s1 = storage.meeting_speaker(earlier, "s1").unwrap();
        assert_eq!(
            (s1.speaker_id, s1.name_source.as_deref(), s1.display_name.as_str()),
            (Some(dana), Some("manual"), "Dana")
        );
    }

    /// A guess seeds a profile that matches the voice from then on, but it never
    /// associates a cluster that is already recorded (design D3).
    #[test]
    fn a_guess_enrollment_never_backfills_an_earlier_cluster() {
        use crate::listen::storage::Cluster;

        let (_dir, storage) = storage();
        let earlier = storage.create_active_meeting("meeting", "earlier", 0).unwrap();
        storage.transaction(|tx| Cluster::ensure(tx, earlier, "s0", 1).map(|_| ())).unwrap();
        let john_voice = unit_normalized(&[0.6, 0.8]);
        save_meeting_centroids(&storage.conn(), earlier, &[("s0".into(), john_voice.clone())]).unwrap();

        let john = storage.ensure_speaker("John Chen").unwrap();
        enroll(&storage.conn(), john, &john_voice, Enrollment::Guess, 0).unwrap();

        let s0 = storage.meeting_speaker(earlier, "s0").unwrap();
        assert!(s0.speaker_id.is_none());
        assert!(s0.name_source.is_none());
        assert_eq!(s0.display_name, "Speaker 1");
        // The guess is still matchable going forward.
        assert_eq!(match_profile(&storage.conn(), &john_voice).unwrap(), Some(john));
    }

    /// The end-to-end flow across three meetings: naming a person teaches their
    /// voice (D3), a later meeting recognizes it on the live tick (D4/D5), an
    /// earlier unbound cluster is backfilled by retro (D6), and a second cluster
    /// of the same person folds into the first (D7) - never leaving a duplicate.
    #[test]
    fn a_named_voice_is_recognized_later_and_merged_across_meetings() {
        use crate::listen::storage::Cluster;

        let (_dir, storage) = storage();
        let john_voice = unit_normalized(&[0.6, 0.8]);
        let dana_voice = unit_normalized(&[0.8, -0.6]);

        // An earlier meeting talks but is never named: only its voiceprint is stored,
        // so nothing can match it until a profile exists.
        let earlier = storage.create_active_meeting("meeting", "earlier", 0).unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, earlier, "s0", 1)?;
                Ok(())
            })
            .unwrap();
        save_meeting_centroids(&storage.conn(), earlier, &[("s0".into(), john_voice.clone())]).unwrap();

        // A later meeting names John by hand; at stop his voiceprint is persisted and
        // enrolled, which retro-binds the earlier cluster in the same pass (D3/D6).
        let first = storage.create_active_meeting("meeting", "first", 0).unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, first, "s0", 1)?;
                Ok(())
            })
            .unwrap();
        storage.rename_meeting_speaker(first, "s0", "John Chen", None, None).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        storage
            .transaction(|tx| {
                save_meeting_centroids(tx, first, &[("s0".into(), john_voice.clone())])?;
                enroll_meeting_bindings(tx, first)
            })
            .unwrap();

        let backfilled = storage.meeting_speaker(earlier, "s0").unwrap();
        assert_eq!(
            (backfilled.speaker_id, backfilled.name_source.as_deref(), backfilled.display_name.as_str()),
            (Some(john), Some("retro"), "John Chen")
        );

        // The next meeting hears John's voice in two clusters: the live tick matches
        // the profile (D4/D5) and the second match folds into the first (D7), leaving
        // one speaker rather than a duplicate.
        let next = storage.create_active_meeting("meeting", "next", 0).unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, next, "s5", 1)?;
                Cluster::ensure(tx, next, "s6", 2)?;
                Ok(())
            })
            .unwrap();
        assert_eq!(storage.match_voice_profile(&john_voice).unwrap(), Some(john));
        assert_eq!(storage.match_voice_profile(&dana_voice).unwrap(), None);
        storage.bind_by_profile(next, "s5", john).unwrap();
        storage.bind_by_profile(next, "s6", john).unwrap();

        let survivors = storage.list_meeting_speakers(next).unwrap();
        assert_eq!(survivors.len(), 1);
        assert_eq!(
            (survivors[0].cluster_key.as_str(), survivors[0].speaker_id, survivors[0].name_source.as_deref()),
            ("s5", Some(john), Some("profile"))
        );
    }

    /// Naming a cluster mid-meeting weights its enrollment by the cluster's
    /// non-overlapping speech: nine clean seconds weigh four, while a cluster
    /// with only overlapping lines weighs one (design D4).
    #[test]
    fn a_named_cluster_weighs_its_usable_speech() {
        use crate::listen::storage::Cluster;

        let (_dir, storage) = storage();
        let meeting = storage.create_active_meeting("meeting", "weight", 0).unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, meeting, "s0", 1)?;
                Cluster::ensure(tx, meeting, "s1", 2)?;
                Ok(())
            })
            .unwrap();
        let clean = unit_normalized(&[0.6, 0.8]);
        let overlapping = unit_normalized(&[0.8, -0.6]);
        storage
            .transaction(|tx| {
                save_meeting_centroids(
                    tx,
                    meeting,
                    &[("s0".into(), clean.clone()), ("s1".into(), overlapping.clone())],
                )?;
                for (key, start_ms, end_ms, is_overlapping) in [
                    ("s0", 0i64, 4000i64, false),
                    ("s0", 4000, 9000, false),
                    ("s0", 9000, 15000, true),
                    ("s1", 0, 6000, true),
                ] {
                    tx.execute(
                        "INSERT INTO segments (meeting_id, cluster_key, start_ms, end_ms, text,
                             is_overlapping, uuid, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, 'line', ?5, ?6, 1, 1)",
                        rusqlite::params![
                            meeting,
                            key,
                            start_ms,
                            end_ms,
                            is_overlapping,
                            uuid::Uuid::new_v4().to_string()
                        ],
                    )?;
                }
                Ok(())
            })
            .unwrap();

        let john = storage.ensure_speaker("John Chen").unwrap();
        let dana = storage.ensure_speaker("Dana").unwrap();
        storage.rename_meeting_speaker(meeting, "s0", "John Chen", None, None).unwrap();
        storage.rename_meeting_speaker(meeting, "s1", "Dana", None, None).unwrap();

        let stored = all_prototypes(&storage.conn()).unwrap();
        let john_prototype = stored.iter().find(|prototype| prototype.person_id == john).unwrap();
        let dana_prototype = stored.iter().find(|prototype| prototype.person_id == dana).unwrap();
        assert_eq!(john_prototype.weight, 4);
        assert_eq!(dana_prototype.weight, 1);
    }

    /// The stop-time sweep passes the cluster's usable speech into enrollment
    /// just like the live binding does (design D4/D6).
    #[test]
    fn the_stop_sweep_weighs_the_cluster_usable_speech() {
        use crate::listen::storage::Cluster;

        let (_dir, storage) = storage();
        let meeting = storage.create_active_meeting("meeting", "sweep", 0).unwrap();
        storage.transaction(|tx| Cluster::ensure(tx, meeting, "s0", 1).map(|_| ())).unwrap();
        // Naming before the centroid exists enrolls nothing yet.
        storage.rename_meeting_speaker(meeting, "s0", "John Chen", None, None).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        assert!(all_prototypes(&storage.conn()).unwrap().is_empty());

        // Six seconds of clean speech weigh three units at the stop sweep.
        let voice = unit_normalized(&[0.6, 0.8]);
        storage
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO segments (meeting_id, cluster_key, start_ms, end_ms, text,
                         is_overlapping, uuid, created_at, updated_at)
                     VALUES (?1, 's0', 0, 6000, 'line', 0, ?2, 1, 1)",
                    rusqlite::params![meeting, uuid::Uuid::new_v4().to_string()],
                )?;
                save_meeting_centroids(tx, meeting, &[("s0".into(), voice.clone())])?;
                enroll_meeting_bindings(tx, meeting)
            })
            .unwrap();

        let stored = all_prototypes(&storage.conn()).unwrap();
        assert_eq!((stored.len(), stored[0].person_id, stored[0].weight), (1, john, 3));
    }
}
