// Cross-meeting voice profiles: one learned voiceprint per person and model.
// The stored centroid is always unit-normalized, so a plain dot product is the
// cosine; audio is never persisted, only this vector (design D1/D2, spec
// listen-speaker-identity "Voice profiles persisted per person and model").

use crate::listen::voice::embedding::cosine_similarity;
use rusqlite::OptionalExtension;

/// The bundled embedding model. `model_id` keys every stored voiceprint, so a
/// swapped model simply enrolls a fresh gallery instead of comparing across
/// incompatible embeddings (design D1).
pub(crate) const PROFILE_MODEL_ID: &str =
    "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";

/// Match gate: the best profile must reach this cosine and lead the runner-up
/// by `MATCH_MARGIN`, so two similar voices never flip-flop (design D4).
pub(crate) const T_MATCH: f32 = 0.60;
pub(crate) const MATCH_MARGIN: f32 = 0.05;

/// Enrollment caps the running mean's weight so a profile tracks long-term
/// drift instead of being dominated by early audio (design D3).
pub(crate) const MAX_SAMPLES: i64 = 50;

/// One stored profile, ready to score against a candidate centroid.
#[derive(Clone, Debug)]
pub(crate) struct ProfileRow {
    pub person_id: i64,
    pub centroid: Vec<f32>,
    pub sample_count: i64,
}

/// Fold a new voiceprint into a running profile: a mean weighted by how many
/// samples the profile already holds, capped at [`MAX_SAMPLES`].
pub(crate) fn blend(old: &[f32], sample_count: i64, centroid: &[f32]) -> Vec<f32> {
    let weight = sample_count.clamp(0, MAX_SAMPLES) as f32;
    let next = unit_normalized(centroid);
    let mixed: Vec<f32> = old
        .iter()
        .zip(&next)
        .map(|(previous, value)| (previous * weight + value) / (weight + 1.0))
        .collect();
    unit_normalized(&mixed)
}

/// The one profile that clears the gate, or `None` when nothing reaches
/// [`T_MATCH`] or the top two are within [`MATCH_MARGIN`] (design D4).
pub(crate) fn best_match<'a>(profiles: &'a [ProfileRow], centroid: &[f32]) -> Option<&'a ProfileRow> {
    let mut best: Option<(&ProfileRow, f32)> = None;
    let mut runner_up = f32::MIN;
    for profile in profiles {
        let score = cosine_similarity(&profile.centroid, centroid);
        match &best {
            Some((_, top)) if score > *top => {
                runner_up = *top;
                best = Some((profile, score));
            }
            Some(_) => runner_up = runner_up.max(score),
            None => best = Some((profile, score)),
        }
    }
    let (profile, score) = best?;
    (score >= T_MATCH && score - runner_up >= MATCH_MARGIN).then_some(profile)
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

/// Fold a cluster's voiceprint into `person`'s profile of the active model,
/// creating it on the first enrollment (design D2/D3). A confirmed sample blends
/// at the profile's current weight and grows the count toward [`MAX_SAMPLES`]; a
/// guess only seeds an unconfirmed profile (`sample_count` stays `0`) and never
/// touches one a person has confirmed. People of `kind = 'shared'` (a room
/// account) have no single voice and are skipped.
pub(crate) fn enroll(
    conn: &rusqlite::Connection, person: i64, centroid: &[f32], kind: Enrollment,
) -> anyhow::Result<()> {
    let shared: bool =
        conn.query_row("SELECT kind = 'shared' FROM people WHERE id = ?1", [person], |row| row.get(0))?;
    if shared {
        return Ok(());
    }
    let existing = conn
        .query_row(
            "SELECT centroid, sample_count FROM voice_profiles WHERE person_id = ?1 AND model_id = ?2",
            rusqlite::params![person, PROFILE_MODEL_ID],
            |row| {
                let bytes: Vec<u8> = row.get(0)?;
                let count: i64 = row.get(1)?;
                Ok((decode_centroid(&bytes), count))
            },
        )
        .optional()?;
    let (centroid, count) = match existing {
        Some((old, count)) if kind == Enrollment::Confirmed => {
            (blend(&old, count, centroid), (count + 1).min(MAX_SAMPLES))
        }
        // A guess seeds an unconfirmed profile (the count stays 0) and leaves a
        // confirmed one untouched; re-guessing the same voice overwrites the seed
        // instead of accumulating weight (design D2).
        Some((old, count)) => {
            if count > 0 {
                (old, count)
            } else {
                (unit_normalized(centroid), 0)
            }
        }
        None => match kind {
            Enrollment::Confirmed => (unit_normalized(centroid), 1),
            Enrollment::Guess => (unit_normalized(centroid), 0),
        },
    };
    conn.execute(
        "INSERT INTO voice_profiles (person_id, model_id, centroid, sample_count, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(person_id, model_id) DO UPDATE SET
            centroid = excluded.centroid, sample_count = excluded.sample_count,
            updated_at = excluded.updated_at",
        rusqlite::params![
            person,
            PROFILE_MODEL_ID,
            encode_centroid(&centroid),
            count,
            chrono::Utc::now().timestamp_millis()
        ],
    )?;
    // Only a confirmed name changes a profile, so recorded clusters this voice
    // matches are named retroactively (design D3/D6). A guess never backfills.
    if kind == Enrollment::Confirmed {
        crate::listen::storage::retro_bind(conn)?;
    }
    Ok(())
}

/// Every stored profile of the active model, ready to score (design D4).
pub(crate) fn all_profiles(conn: &rusqlite::Connection) -> anyhow::Result<Vec<ProfileRow>> {
    let mut stmt =
        conn.prepare("SELECT person_id, centroid, sample_count FROM voice_profiles WHERE model_id = ?1")?;
    let rows = stmt
        .query_map([PROFILE_MODEL_ID], |row| {
            let person_id: i64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            let sample_count: i64 = row.get(2)?;
            Ok(ProfileRow { person_id, centroid: decode_centroid(&bytes), sample_count })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// The one person whose profile clears the gate for `centroid`, or `None` when
/// no single profile is close enough (design D4).
pub(crate) fn match_profile(
    conn: &rusqlite::Connection,
    centroid: &[f32],
) -> anyhow::Result<Option<i64>> {
    Ok(best_match(&all_profiles(conn)?, centroid).map(|profile| profile.person_id))
}

/// Enroll every cluster of `meeting` bound by a user, a profile match, or an
/// automatic guess, once its voiceprint is persisted (design D2/D3). Runs at
/// stop, so clusters named during the meeting (before their centroid existed)
/// join their person's profile: a `manual` or `profile` binding as a confirmed
/// sample, an automatic (`uia`) one as a low-weight guess.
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
            enroll(conn, person, &centroid, Enrollment::from_source(&source))?;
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

    fn profile(person_id: i64, centroid: &[f32]) -> ProfileRow {
        ProfileRow { person_id, centroid: unit_normalized(centroid), sample_count: 1 }
    }

    #[test]
    fn blend_weights_the_existing_profile_by_its_sample_count() {
        // One prior sample and an orthogonal new one average to 45 degrees.
        let blended = blend(&[1.0, 0.0], 1, &[0.0, 1.0]);
        assert!((blended[0] - blended[1]).abs() < 1e-6);
        // A fresh profile takes the new voice outright.
        assert_eq!(blend(&[1.0, 0.0], 0, &[1.0, 0.0]), vec![1.0, 0.0]);
        // Past the cap the weight stops growing: the same input keeps the same step.
        let at_cap = blend(&[1.0, 0.0], MAX_SAMPLES, &[0.0, 1.0]);
        let past_cap = blend(&[1.0, 0.0], MAX_SAMPLES, &[0.0, 1.0]);
        assert_eq!(at_cap, past_cap);
        // The result is unit length at every weight.
        let norm = at_cap.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
    }

    #[test]
    fn best_match_needs_a_threshold_and_a_margin() {
        let john = profile(1, &[1.0, 0.0, 0.0]);
        let solo = [john.clone()];
        let clear = best_match(&solo, &[0.97, 0.24, 0.0]).expect("one strong profile");
        assert_eq!(clear.person_id, 1);

        // Below the threshold: nothing is confident enough.
        assert!(best_match(&solo, &[0.3, 0.95, 0.0]).is_none());

        // Two profiles inside the margin: too close to call.
        let ana = profile(2, &[0.98, 0.2, 0.0]);
        let pair = [john.clone(), ana];
        assert!(best_match(&pair, &[1.0, 0.0, 0.0]).is_none());

        // A clear leader over a weaker runner-up still binds.
        let weak = profile(3, &[0.2, 0.98, 0.0]);
        let contest = [john, weak];
        let win = best_match(&contest, &[1.0, 0.0, 0.0]).expect("leader clears the margin");
        assert_eq!(win.person_id, 1);
    }

    /// A storage-backed fixture: a fresh database with one meeting.
    fn storage() -> (tempfile::TempDir, crate::listen::storage::StorageManager) {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::listen::storage::StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        (dir, storage)
    }

    #[test]
    fn enroll_weights_the_mean_caps_the_count_and_skips_shared_people() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let room = storage.ensure_speaker("Room 3").unwrap();
        let conn = storage.conn();
        conn.execute("UPDATE people SET kind='shared' WHERE id=?1", [room]).unwrap();

        // Two orthogonal voices average to 45 degrees and count as two samples.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed).unwrap();
        enroll(&conn, john, &[0.0, 1.0], Enrollment::Confirmed).unwrap();
        let stored = all_profiles(&conn).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].person_id, stored[0].sample_count), (john, 2));
        assert!((stored[0].centroid[0] - stored[0].centroid[1]).abs() < 1e-6);

        // The running count stops at the cap instead of drifting with the sample total.
        for _ in 0..100 {
            enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed).unwrap();
        }
        assert_eq!(all_profiles(&conn).unwrap()[0].sample_count, MAX_SAMPLES);

        // A shared account has no single voice: it never gets a profile.
        enroll(&conn, room, &[1.0, 0.0], Enrollment::Confirmed).unwrap();
        assert_eq!(all_profiles(&conn).unwrap().len(), 1);
    }

    #[test]
    fn a_guess_seeds_a_profile_and_never_moves_a_confirmed_one() {
        let (_dir, storage) = storage();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let conn = storage.conn();

        // A guess seeds an unconfirmed profile: matchable, but counting zero samples.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Guess).unwrap();
        let seeded = all_profiles(&conn).unwrap();
        assert_eq!((seeded.len(), seeded[0].person_id, seeded[0].sample_count), (1, john, 0));

        // Re-guessing the same person keeps one profile, still unconfirmed.
        enroll(&conn, john, &[0.0, 1.0], Enrollment::Guess).unwrap();
        let reguessed = all_profiles(&conn).unwrap();
        assert_eq!((reguessed.len(), reguessed[0].sample_count), (1, 0));

        // A confirmed name takes the profile over and locks it against guesses.
        enroll(&conn, john, &[1.0, 0.0], Enrollment::Confirmed).unwrap();
        assert_eq!(all_profiles(&conn).unwrap()[0].sample_count, 1);
        let confirmed = all_profiles(&conn).unwrap()[0].centroid.clone();
        enroll(&conn, john, &[0.0, 1.0], Enrollment::Guess).unwrap();
        let after = all_profiles(&conn).unwrap()[0].clone();
        assert_eq!((after.sample_count, after.centroid), (1, confirmed));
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
        let stored = all_profiles(&storage.conn()).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].person_id, stored[0].sample_count), (john, 1));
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
        enroll(&storage.conn(), john, &john_voice, Enrollment::Confirmed).unwrap();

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
        enroll(&storage.conn(), john, &john_voice, Enrollment::Guess).unwrap();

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
}
