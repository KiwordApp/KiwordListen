use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use specta::Type;

use super::{
    bump_meeting_revision, ensure_live_meeting, is_live_meeting, naming, SegmentInput,
    StorageManager,
};
use crate::listen::migrations;
use crate::listen::voice::profiles;

#[derive(Debug, Serialize, Type)]
pub struct MeetingSpeaker {
    pub cluster_key: String,
    pub side: String,
    pub display_index: i64,
    pub speaker_id: Option<i64>,
    /// `manual` once a person confirmed or chose the name, `uia` while it is only an
    /// automatic guess, `None` while the cluster is still unknown. A `manual` cluster
    /// without a person is one the user explicitly set back to unknown.
    pub name_source: Option<String>,
    pub display_name: String,
    /// Open-mic coverage behind an automatic name; diagnostic only.
    pub bound_score: Option<f64>,
}

// Redirects always point directly to a survivor, including after chained merges.
const LOOKUP: &str = "SELECT c.cluster_key, c.side, c.display_index, c.speaker_id,
    c.name_source, COALESCE(p.name, 'Speaker ' || c.display_index), c.bound_score
    FROM meeting_speakers original
    JOIN meeting_speakers c ON c.meeting_id = original.meeting_id
      AND c.cluster_key = COALESCE(original.merged_into, original.cluster_key)
    LEFT JOIN people p ON p.id = c.speaker_id";

fn speaker_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MeetingSpeaker> {
    Ok(MeetingSpeaker {
        cluster_key: row.get(0)?, side: row.get(1)?, display_index: row.get(2)?,
        speaker_id: row.get(3)?, name_source: row.get(4)?, display_name: row.get(5)?,
        bound_score: row.get(6)?,
    })
}

pub(crate) struct Cluster;

impl Cluster {
    pub(crate) fn lookup(conn: &Connection, meeting: i64, key: &str) -> Result<MeetingSpeaker> {
        Ok(conn.query_row(
            &format!("{LOOKUP} WHERE original.meeting_id = ?1 AND original.cluster_key = ?2"),
            params![meeting, key], speaker_row,
        ).with_context(|| format!("meeting {meeting} has no cluster {key}"))?)
    }

    pub(crate) fn ensure(conn: &Connection, meeting: i64, key: &str, index: usize) -> Result<MeetingSpeaker> {
        let now = migrations::now_ms();
        conn.execute("INSERT INTO meeting_speakers (meeting_id, cluster_key, side, display_index,
                uuid, created_at, updated_at)
            VALUES (?1, ?2, 'far', ?3, ?4, ?5, ?5) ON CONFLICT(meeting_id, cluster_key) DO NOTHING",
            params![meeting, key, index as i64, uuid::Uuid::new_v4().to_string(), now])?;
        Self::lookup(conn, meeting, key)
    }

    /// Point a cluster at a person and relabel every row it already wrote.
    pub(crate) fn bind(
        conn: &Connection, meeting: i64, key: &str, person: i64, source: &str, score: Option<f64>,
    ) -> Result<()> {
        conn.execute("UPDATE meeting_speakers SET speaker_id=?3, name_source=?4, bound_score=?5,
            updated_at=?6 WHERE meeting_id=?1 AND cluster_key=?2",
            params![meeting, key, person, source, score, migrations::now_ms()])?;
        sync_binding(conn, meeting, key)?;
        enroll_binding(conn, meeting, key, person, source)
    }

    /// Take a cluster's person away. `lock` records that a user did it, so the
    /// automatic naming leaves the cluster unknown from then on.
    pub(crate) fn unbind(conn: &Connection, meeting: i64, key: &str, lock: bool) -> Result<()> {
        conn.execute("UPDATE meeting_speakers SET speaker_id=NULL, bound_score=NULL,
            name_source=?3, updated_at=?4 WHERE meeting_id=?1 AND cluster_key=?2",
            params![meeting, key, lock.then_some("manual"), migrations::now_ms()])?;
        sync_binding(conn, meeting, key)
    }

    /// The surviving cluster of `meeting` already bound to `person`, if any (D7).
    pub(crate) fn bound_key(conn: &Connection, meeting: i64, person: i64) -> Result<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT cluster_key FROM meeting_speakers
                 WHERE meeting_id = ?1 AND speaker_id = ?2 AND merged_into IS NULL
                 ORDER BY display_index LIMIT 1",
                params![meeting, person],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub(crate) fn write_segment(
        conn: &Connection, meeting: i64, input: &SegmentInput, cluster: Option<&MeetingSpeaker>,
        replace: Option<i64>,
    ) -> Result<i64> {
        let person = cluster.map_or(input.speaker_id, |c| c.speaker_id);
        let label = cluster.filter(|c| c.speaker_id.is_none()).map(|c| c.display_name.as_str());
        let key = cluster.map(|c| c.cluster_key.as_str());
        let values = params![meeting, person, label, key, input.start_ms, input.end_ms,
            input.text, input.chapter_title, input.is_overlapping];
        if let Some(id) = replace {
            ensure!(conn.execute("UPDATE segments SET speaker_id=?2, speaker_label=?3, cluster_key=?4,
                start_ms=?5, end_ms=?6, text=?7, chapter_title=?8, is_overlapping=?9, updated_at=?10
                WHERE meeting_id=?1 AND id=?11", rusqlite::params_from_iter(
                    values.iter().copied()
                        .chain(std::iter::once(&migrations::now_ms() as &dyn rusqlite::ToSql))
                        .chain(std::iter::once(&id as &dyn rusqlite::ToSql))
                ))? == 1, "segment {id} not found");
            Ok(id)
        } else {
            let now = migrations::now_ms();
            conn.execute("INSERT INTO segments (meeting_id, speaker_id, speaker_label, cluster_key,
                    start_ms, end_ms, text, chapter_title, is_overlapping, uuid, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                params![meeting, person, label, key, input.start_ms, input.end_ms,
                    input.text, input.chapter_title, input.is_overlapping,
                    uuid::Uuid::new_v4().to_string(), now])?;
            Ok(conn.last_insert_rowid())
        }
    }
}

impl StorageManager {
    pub(crate) fn transaction<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = work(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    pub fn list_meeting_speakers(&self, meeting: i64) -> Result<Vec<MeetingSpeaker>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(&format!("{LOOKUP} WHERE original.meeting_id = ?1
            AND original.merged_into IS NULL ORDER BY c.display_index"))?;
        let rows = stmt.query_map([meeting], speaker_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    pub(crate) fn meeting_speaker(&self, meeting: i64, key: &str) -> Result<MeetingSpeaker> {
        Cluster::lookup(&self.lock_conn(), meeting, key)
    }

    /// The meeting's far clusters still waiting for a name (design D4/D5):
    /// unbound, not merged, and not locked by the user (`manual` with no person
    /// means the user took the name away and the automatic passes leave it).
    pub(crate) fn unnamed_far_clusters(&self, meeting: i64) -> Result<Vec<String>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT cluster_key FROM meeting_speakers
             WHERE meeting_id = ?1 AND side = 'far' AND speaker_id IS NULL AND merged_into IS NULL
               AND (name_source IS NULL OR name_source = 'uia')
             ORDER BY display_index",
        )?;
        let keys = stmt.query_map([meeting], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// Every surviving far cluster of `meeting`, named or not (design D1): the keys
    /// whose live voiceprints the naming tick persists, so a naming made while the
    /// meeting records can enroll that voice right away.
    pub(crate) fn far_cluster_keys(&self, meeting: i64) -> Result<Vec<String>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT cluster_key FROM meeting_speakers
             WHERE meeting_id = ?1 AND side = 'far' AND merged_into IS NULL
             ORDER BY display_index",
        )?;
        let keys = stmt.query_map([meeting], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// The person whose stored voice profile matches `centroid`, if exactly one
    /// clears the gate by the required margin (design D4).
    pub(crate) fn match_voice_profile(&self, centroid: &[f32]) -> Result<Option<i64>> {
        profiles::match_profile(&self.lock_conn(), centroid)
    }

    /// Bind a cluster to the person its voiceprint matched, with the `profile`
    /// name source (design D5); that outranks a later UIA guess.
    pub(crate) fn bind_by_profile(&self, meeting: i64, key: &str, person: i64) -> Result<()> {
        self.transaction(|tx| bind_or_merge(tx, meeting, key, person, "profile"))
    }

    /// Name a cluster after a person: the one the user selected by `person_id` when they
    /// picked an existing entry, or the person the typed `name` uniquely resolves to
    /// (a new one when nobody holds it). `uia_name` is the roster name the user picked as
    /// the candidate; when the person is called something else it becomes an alias, so the
    /// next meeting that shows that roster name lands on the same person. An ambiguous
    /// typed name is an error: the caller sends the selected person id instead.
    pub fn rename_meeting_speaker(
        &self, meeting: i64, key: &str, name: &str, person_id: Option<i64>, uia_name: Option<&str>,
    ) -> Result<()> {
        let name = name.trim();
        ensure!(!name.is_empty() && name != super::UNKNOWN_SPEAKER, "choose a person's name");
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            let cluster = Cluster::lookup(tx, meeting, key)?;
            let person = target_person(tx, name, person_id)?;
            Cluster::bind(tx, meeting, &cluster.cluster_key, person, "manual", None)?;
            if let Some(uia) = uia_name {
                naming::record_name(tx, person, uia, "uia")?;
            }
            bump_meeting_revision(tx, meeting)
        })
    }

    /// Accept an automatic name as it is. Binding it as `manual` turns the guess
    /// into a confirmed sample, which takes the person's profile over from the
    /// unconfirmed voiceprint it seeded (design D4); the automatic naming never
    /// touches a confirmed cluster again.
    pub fn confirm_meeting_speaker(&self, meeting: i64, key: &str) -> Result<()> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            let cluster = Cluster::lookup(tx, meeting, key)?;
            let Some(person) = cluster.speaker_id else {
                anyhow::bail!("{} has no name to confirm", cluster.display_name);
            };
            Cluster::bind(tx, meeting, &cluster.cluster_key, person, "manual", None)?;
            // Confirming also re-enrolls the voice sample, so the revision moves.
            bump_meeting_revision(tx, meeting)
        })
    }

    /// Set a cluster back to "Speaker N" and keep the automatic naming away from it.
    pub fn clear_meeting_speaker(&self, meeting: i64, key: &str) -> Result<()> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            let cluster = Cluster::lookup(tx, meeting, key)?;
            let was_bound = cluster.speaker_id.is_some();
            Cluster::unbind(tx, meeting, &cluster.cluster_key, true)?;
            // Clearing an already-unknown cluster writes nothing.
            if was_bound {
                bump_meeting_revision(tx, meeting)?;
            }
            Ok(())
        })
    }

    /// Attribute one transcript line to a person: the manual fix for a far-side
    /// line the live clustering left unresolved, so it can be named right where
    /// it is read.
    pub fn assign_segment_speaker(
        &self, meeting: i64, segment_id: i64, name: &str, person_id: Option<i64>,
    ) -> Result<()> {
        self.assign_segments_speaker(meeting, &[segment_id], name, person_id)
    }

    /// Attribute several transcript lines to one person at once. The lines join
    /// that person's cluster, or found one when they do not speak here yet, so
    /// the Speakers card lists them like any other voice and the lines read as
    /// their name. Far-side lines the clustering left unresolved often all come
    /// from one person, so this saves naming them one at a time. Only a line
    /// that carries no cluster can be moved: one the clustering already
    /// attributed is renamed through its cluster, not split off a row at a time.
    /// The person is the one the user selected by `person_id`, or the person the
    /// typed `name` uniquely resolves to (a new one when nobody holds it).
    pub fn assign_segments_speaker(
        &self, meeting: i64, segment_ids: &[i64], name: &str, person_id: Option<i64>,
    ) -> Result<()> {
        let name = name.trim();
        ensure!(
            !name.is_empty() && name != super::UNKNOWN_SPEAKER,
            "choose a person's name"
        );
        ensure!(!segment_ids.is_empty(), "choose at least one line");
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            let person = target_person(tx, name, person_id)?;
            for &segment_id in segment_ids {
                ensure!(
                    tx.query_row(
                        "SELECT 1 FROM segments WHERE id=?1 AND meeting_id=?2 AND cluster_key IS NULL",
                        params![segment_id, meeting],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some(),
                    "segment {segment_id} is not an unresolved line of meeting {meeting}"
                );
            }
            // Reuse the person's cluster when they already speak here, so the lines
            // land in the speaker the card already shows; otherwise found one.
            let key = match Cluster::bound_key(tx, meeting, person)? {
                Some(key) => key,
                None => {
                    let index: i64 = tx.query_row(
                        "SELECT COALESCE(MAX(display_index), 0) + 1 FROM meeting_speakers
                         WHERE meeting_id=?1",
                        [meeting],
                        |row| row.get(0),
                    )?;
                    let key = format!("s{}", index - 1);
                    Cluster::ensure(tx, meeting, &key, index as usize)?;
                    key
                }
            };
            Cluster::bind(tx, meeting, &key, person, "manual", None)?;
            for &segment_id in segment_ids {
                tx.execute(
                    "UPDATE segments SET cluster_key=?3, updated_at=?4 WHERE id=?1 AND meeting_id=?2",
                    params![segment_id, meeting, &key, migrations::now_ms()],
                )?;
            }
            sync_binding(tx, meeting, &key)?;
            // One revision bump for the whole batch of reassigned lines.
            bump_meeting_revision(tx, meeting)
        })
    }

    pub fn merge_meeting_speakers(&self, meeting: i64, from: &str, into: &str) -> Result<()> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            if merge_keys(tx, meeting, from, into)? {
                bump_meeting_revision(tx, meeting)?;
            }
            Ok(())
        })
    }

    pub(crate) fn rewrite_cluster_keys(&self, meeting: i64, rewrites: &[(String, String, usize)]) -> Result<()> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting)?;
            let mut changed = false;
            for (from, into, index) in rewrites {
                // The engine may merge a key before it ever appeared in a final line.
                let from_index = from.strip_prefix('s').context("invalid cluster key")?.parse::<usize>()? + 1;
                Cluster::ensure(tx, meeting, from, from_index)?;
                Cluster::ensure(tx, meeting, into, *index)?;
                changed |= merge_keys(tx, meeting, from, into)?;
            }
            // One revision bump per batch transaction, not per merged key.
            if changed {
                bump_meeting_revision(tx, meeting)?;
            }
            Ok(())
        })
    }

    pub(crate) fn speaker_meetings(&self, id: i64) -> Result<Vec<i64>> {
        super::person_meeting_ids(&self.lock_conn(), id)
    }

    pub fn merge_speakers(&self, from: i64, into: i64) -> Result<()> {
        ensure!(from != into && from != self.unknown_speaker_id && into != self.unknown_speaker_id,
            "choose two different people");
        self.transaction(|tx| {
            // Collect before the rewrite; the fold can touch every meeting
            // either person appeared in.
            let mut meeting_ids = super::person_meeting_ids(tx, from)?;
            meeting_ids.extend(super::person_meeting_ids(tx, into)?);
            meeting_ids.sort_unstable();
            meeting_ids.dedup();
            tx.query_row("SELECT id FROM people WHERE id=?1", [into], |_| Ok(()))?;
            let from_name: String = tx
                .query_row("SELECT name FROM people WHERE id=?1", [from], |r| r.get(0))
                .with_context(|| format!("speaker {from} not found"))?;
            let now = migrations::now_ms();
            tx.execute("UPDATE segments SET speaker_id=?2, updated_at=?3 WHERE speaker_id=?1", params![from, into, now])?;
            tx.execute("UPDATE meeting_speakers SET speaker_id=?2, updated_at=?3 WHERE speaker_id=?1", params![from, into, now])?;
            tx.execute("UPDATE person_identifiers SET person_id=?2 WHERE person_id=?1", params![from, into])?;
            // Participation moves too, so a meeting the folded person only sat in silently
            // still lists the survivor. A meeting both were in keeps one row (OR IGNORE).
            tx.execute("UPDATE OR IGNORE meeting_participants SET person_id=?2, updated_at=?3 WHERE person_id=?1",
                params![from, into, now])?;
            ensure!(tx.execute("DELETE FROM people WHERE id=?1", [from])? == 1, "speaker {from} not found");
            // The merged name keeps resolving: a later meeting that shows it lands on the survivor.
            naming::record_name(tx, into, &from_name, "manual")?;
            for meeting_id in meeting_ids {
                // Tombstoned meetings keep their revision frozen for sync.
                if is_live_meeting(tx, meeting_id)? {
                    bump_meeting_revision(tx, meeting_id)?;
                }
            }
            Ok(())
        })
    }
}

/// The person a manual assignment targets: the one the user selected by
/// `person_id`, or the person the typed `name` uniquely resolves to (created
/// when nobody holds it). An ambiguous typed name is an error, so the caller
/// sends the selected id rather than the UI guessing between same-name people.
fn target_person(conn: &Connection, name: &str, person_id: Option<i64>) -> Result<i64> {
    match person_id {
        Some(id) => {
            ensure!(
                conn.query_row("SELECT 1 FROM people WHERE id=?1", [id], |_| Ok(()))
                    .optional()?
                    .is_some(),
                "person {id} not found"
            );
            Ok(id)
        }
        None => naming::person_for_name(conn, name),
    }
}

/// Point a cluster at a person, folding it into an already-bound cluster of that
/// same person when the meeting has one, so a voice never leaves two speakers
/// (design D7). `retro` bindings never enroll, so this cannot recurse.
fn bind_or_merge(conn: &Connection, meeting: i64, key: &str, person: i64, source: &str) -> Result<()> {
    match Cluster::bound_key(conn, meeting, person)? {
        Some(existing) if existing != key => merge_keys(conn, meeting, key, &existing).map(|_| ())?,
        _ => Cluster::bind(conn, meeting, key, person, source, None)?,
    }
    // The binding or fold rewrote this meeting's speaker attribution, whether
    // it came from the live naming tick or the retroactive pass. Tombstoned
    // meetings keep their revision frozen for sync.
    if is_live_meeting(conn, meeting)? {
        bump_meeting_revision(conn, meeting)
    } else {
        Ok(())
    }
}

fn sync_binding(conn: &Connection, meeting: i64, key: &str) -> Result<()> {
    let c = Cluster::lookup(conn, meeting, key)?;
    let label = c.speaker_id.is_none().then_some(&c.display_name);
    conn.execute("UPDATE segments SET speaker_id=?3, speaker_label=?4, updated_at=?5
        WHERE meeting_id=?1 AND cluster_key=?2",
        params![meeting, key, c.speaker_id, label, migrations::now_ms()])?;
    Ok(())
}

/// Teach the person's voice from a binding the user made, a profile matched, or
/// an automatic guess (design D2/D3/D4). A live meeting has no stored voiceprint
/// until the naming tick persists one, so this is a no-op until then: a `manual`
/// or `profile` binding enrolls a confirmed sample, a `uia` guess a low-weight
/// seed. A `retro` binding never enrolls, so the retroactive pass cannot recurse.
fn enroll_binding(conn: &Connection, meeting: i64, key: &str, person: i64, source: &str) -> Result<()> {
    if !matches!(source, "manual" | "profile" | "uia") {
        return Ok(());
    }
    if let Some(centroid) = profiles::stored_centroid(conn, meeting, key)? {
        let duration = profiles::usable_speech_ms(conn, meeting, key)?;
        profiles::enroll(conn, person, &centroid, profiles::Enrollment::from_source(source), duration)?;
    }
    Ok(())
}

/// Returns `true` when the two keys actually folded into one; folding a key
/// into itself is a no-op that reports `false` so callers leave the revision
/// untouched.
fn merge_keys(conn: &Connection, meeting: i64, from: &str, into: &str) -> Result<bool> {
    let from = Cluster::lookup(conn, meeting, from)?;
    let into = Cluster::lookup(conn, meeting, into)?;
    if from.cluster_key == into.cluster_key {
        return Ok(false);
    }
    // The survivor keeps its own person, except that a person's choice beats a guess.
    let takes_over = from.speaker_id.is_some()
        && (into.speaker_id.is_none()
            || (into.name_source.as_deref() == Some("uia") && from.name_source.as_deref() == Some("manual")));
    if takes_over {
        conn.execute("UPDATE meeting_speakers SET speaker_id=?3, name_source=?4, bound_score=?5,
            updated_at=?6 WHERE meeting_id=?1 AND cluster_key=?2",
            params![meeting, into.cluster_key, from.speaker_id, from.name_source, from.bound_score,
                migrations::now_ms()])?;
    }
    let keys = params![meeting, from.cluster_key, into.cluster_key, migrations::now_ms()];
    conn.execute("UPDATE meeting_speakers SET merged_into=?3, speaker_id=NULL, name_source=NULL,
        bound_score=NULL, updated_at=?4 WHERE meeting_id=?1 AND (cluster_key=?2 OR merged_into=?2)", keys)?;
    conn.execute("UPDATE segments SET cluster_key=?3, updated_at=?4 WHERE meeting_id=?1 AND cluster_key=?2", keys)?;
    sync_binding(conn, meeting, &into.cluster_key)?;
    Ok(true)
}

/// Bind every unbound cluster, in any meeting, whose stored voiceprint matches a
/// profile of the active model (design D6). Called whenever a profile is created
/// or updated; clusters that already carry a person are left untouched. A `retro`
/// binding never enrolls, so this cannot recurse back into the update that ran it.
pub(crate) fn retro_bind(conn: &Connection) -> Result<()> {
    let rows: Vec<(i64, String, Vec<u8>)> = {
        let mut stmt = conn.prepare(
            "SELECT c.meeting_id, c.cluster_key, c.centroid
             FROM meeting_speaker_centroids c
             JOIN meetings m ON m.id = c.meeting_id AND m.deleted_at IS NULL
             JOIN meeting_speakers ms ON ms.meeting_id = c.meeting_id AND ms.cluster_key = c.cluster_key
             WHERE c.model_id = ?1 AND ms.speaker_id IS NULL AND ms.merged_into IS NULL
               AND (ms.name_source IS NULL OR ms.name_source = 'uia')",
        )?;
        let rows = stmt
            .query_map([profiles::PROFILE_MODEL_ID], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    for (meeting, key, bytes) in rows {
        if let Some(person) = profiles::match_profile(conn, &profiles::decode_centroid(&bytes))? {
            bind_or_merge(conn, meeting, &key, person, "retro")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A late profile match to a person already bound in the meeting folds the
    /// two clusters into one speaker and relabels the rows written under the
    /// later key (design D7).
    #[test]
    fn a_profile_match_to_an_existing_person_merges_and_relabels() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "merge", 0).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        storage
            .transaction(|tx| {
                Cluster::ensure(tx, meeting, "s0", 1)?;
                Cluster::ensure(tx, meeting, "s1", 2)?;
                Cluster::bind(tx, meeting, "s0", john, "manual", None)
            })
            .unwrap();

        // A row already written under the later (still unnamed) key.
        let later = Cluster::lookup(&storage.conn(), meeting, "s1").unwrap();
        let input = SegmentInput {
            speaker_id: None,
            start_ms: 0,
            end_ms: 1000,
            text: "hello".into(),
            chapter_title: None,
            is_overlapping: false,
        };
        let id = storage
            .transaction(|tx| Cluster::write_segment(tx, meeting, &input, Some(&later), None))
            .unwrap();

        // The voiceprint matches John, who already speaks as s0.
        storage.bind_by_profile(meeting, "s1", john).unwrap();

        let survivors = storage.list_meeting_speakers(meeting).unwrap();
        assert_eq!(survivors.len(), 1);
        assert_eq!(survivors[0].cluster_key, "s0");
        let redirected = storage.meeting_speaker(meeting, "s1").unwrap();
        assert_eq!(
            (redirected.cluster_key.as_str(), redirected.speaker_id),
            ("s0", Some(john))
        );
        let (key, speaker): (Option<String>, Option<i64>) = storage
            .conn()
            .query_row("SELECT cluster_key, speaker_id FROM segments WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((key.as_deref(), speaker), (Some("s0"), Some(john)));
    }

    /// An automatic (`uia`) name seeds an unconfirmed profile, while a `retro`
    /// binding is not an enrollment at all (design D3/D4).
    #[test]
    fn an_automatic_name_seeds_an_unconfirmed_profile_and_retro_never_enrolls() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "seed", 0).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        storage
            .transaction(|tx| Cluster::ensure(tx, meeting, "s0", 1).map(|_| ()))
            .unwrap();
        let voice = profiles::unit_normalized(&[0.6, 0.8]);
        storage
            .transaction(|tx| profiles::save_meeting_centroids(tx, meeting, &[("s0".into(), voice)]))
            .unwrap();

        // The automatic naming binds with `uia`, which seeds an unconfirmed profile.
        storage.transaction(|tx| Cluster::bind(tx, meeting, "s0", john, "uia", Some(0.9))).unwrap();
        let seeded = profiles::all_prototypes(&storage.conn()).unwrap();
        assert_eq!((seeded.len(), seeded[0].person_id, seeded[0].weight), (1, john, 0));

        // A retro binding never enrolls: it neither creates nor changes a profile.
        let dana = storage.ensure_speaker("Dana").unwrap();
        storage.transaction(|tx| Cluster::bind(tx, meeting, "s0", dana, "retro", None)).unwrap();
        let after = profiles::all_prototypes(&storage.conn()).unwrap();
        assert_eq!((after.len(), after[0].person_id, after[0].weight), (1, john, 0));
    }

    /// Confirming an automatic name turns the guess into a confirmed sample: the
    /// count rises from 0 to 1 and the cluster's voiceprint replaces the seed
    /// (design D4).
    #[test]
    fn confirming_an_automatic_name_confirms_the_profile() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "confirm", 0).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        storage
            .transaction(|tx| Cluster::ensure(tx, meeting, "s0", 1).map(|_| ()))
            .unwrap();
        let voice = profiles::unit_normalized(&[0.6, 0.8]);
        storage
            .transaction(|tx| {
                profiles::save_meeting_centroids(tx, meeting, &[("s0".into(), voice.clone())])
            })
            .unwrap();
        storage.transaction(|tx| Cluster::bind(tx, meeting, "s0", john, "uia", Some(0.9))).unwrap();
        assert_eq!(profiles::all_prototypes(&storage.conn()).unwrap()[0].weight, 0);

        storage.confirm_meeting_speaker(meeting, "s0").unwrap();

        let confirmed = profiles::all_prototypes(&storage.conn()).unwrap();
        assert_eq!((confirmed[0].person_id, confirmed[0].weight), (john, 1));
        for (a, b) in confirmed[0].centroid.iter().zip(&voice) {
            assert!((a - b).abs() < 1e-6);
        }
        let speaker = storage.meeting_speaker(meeting, "s0").unwrap();
        assert_eq!(speaker.name_source.as_deref(), Some("manual"));
    }

    /// End to end: an automatic guess seeds a profile that matches the voice in a
    /// later meeting yet backfills nothing earlier; a user naming the cluster makes
    /// it a confirmed sample that does backfill (design D2/D3/D4).
    #[test]
    fn a_guess_matches_later_but_backfills_nothing_until_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let john = storage.ensure_speaker("John Chen").unwrap();
        let voice = profiles::unit_normalized(&[0.6, 0.8]);

        // An earlier meeting holds this voice unnamed, with its voiceprint stored.
        let earlier = storage.create_active_meeting("meeting", "earlier", 0).unwrap();
        storage.transaction(|tx| Cluster::ensure(tx, earlier, "s0", 1).map(|_| ())).unwrap();
        storage
            .transaction(|tx| {
                profiles::save_meeting_centroids(tx, earlier, &[("s0".into(), voice.clone())])
            })
            .unwrap();

        // A meeting names the voice only automatically: the guess seeds a profile.
        let guess_meeting = storage.create_active_meeting("meeting", "guess", 0).unwrap();
        storage.transaction(|tx| Cluster::ensure(tx, guess_meeting, "s0", 1).map(|_| ())).unwrap();
        storage
            .transaction(|tx| {
                profiles::save_meeting_centroids(tx, guess_meeting, &[("s0".into(), voice.clone())])
            })
            .unwrap();
        storage.transaction(|tx| Cluster::bind(tx, guess_meeting, "s0", john, "uia", Some(0.9))).unwrap();

        // The guess is matchable going forward...
        assert_eq!(storage.match_voice_profile(&voice).unwrap(), Some(john));
        // ...but it never relabels the earlier recorded cluster.
        let earlier_speaker = storage.meeting_speaker(earlier, "s0").unwrap();
        assert!(earlier_speaker.speaker_id.is_none());
        assert!(earlier_speaker.name_source.is_none());

        // A user confirms the name, which backfills the earlier cluster by retro.
        storage.confirm_meeting_speaker(guess_meeting, "s0").unwrap();
        assert_eq!(profiles::all_prototypes(&storage.conn()).unwrap()[0].weight, 1);
        let backfilled = storage.meeting_speaker(earlier, "s0").unwrap();
        assert_eq!(
            (backfilled.speaker_id, backfilled.name_source.as_deref()),
            (Some(john), Some("retro"))
        );
    }

    /// A line the clustering left unresolved can be attributed to a person by
    /// hand: it joins a cluster bound to them, so the line shows their name and
    /// the Speakers card lists them beside the other voices. A line that already
    /// belongs to a cluster is refused: those are renamed through the cluster,
    /// not split off one row at a time. The unknown speaker is not a choice.
    #[test]
    fn an_unresolved_line_can_be_assigned_to_a_person() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "assign", 0).unwrap();
        storage
            .transaction(|tx| Cluster::ensure(tx, meeting, "s0", 1).map(|_| ()))
            .unwrap();

        // The line the clustering left as Unknown Speaker (no cluster key).
        let input = SegmentInput {
            speaker_id: Some(storage.unknown_speaker_id()),
            start_ms: 0,
            end_ms: 1000,
            text: "unattributed".into(),
            chapter_title: None,
            is_overlapping: false,
        };
        let id = storage
            .transaction(|tx| Cluster::write_segment(tx, meeting, &input, None, None))
            .unwrap();

        storage.assign_segment_speaker(meeting, id, "Kevin", None).unwrap();
        let (key, resolved): (Option<String>, String) = storage
            .conn()
            .query_row(
                "SELECT raw.cluster_key, seg.speaker_name FROM resolved_listen_segments seg
                 JOIN segments raw ON raw.id = seg.id WHERE seg.id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((key.as_deref(), resolved.as_str()), (Some("s1"), "Kevin"));
        // The new cluster is the Speakers card's next speaker, beside s0.
        let survivors = storage.list_meeting_speakers(meeting).unwrap();
        assert_eq!(survivors.len(), 2);
        let kevin = survivors.iter().find(|s| s.display_name == "Kevin").unwrap();
        assert_eq!((kevin.cluster_key.as_str(), kevin.speaker_id.is_some()), ("s1", true));

        // A line the clustering already attributed belongs to its cluster.
        let cluster = storage.meeting_speaker(meeting, "s0").unwrap();
        let attributed = storage
            .transaction(|tx| {
                Cluster::write_segment(
                    tx,
                    meeting,
                    &SegmentInput { speaker_id: None, ..input.clone() },
                    Some(&cluster),
                    None,
                )
            })
            .unwrap();
        assert!(storage.assign_segment_speaker(meeting, attributed, "Kevin", None).is_err());
        // Two more lines for the same person join their existing cluster in one step.
        let extra: Vec<i64> = (0..2)
            .map(|_| {
                storage
                    .transaction(|tx| Cluster::write_segment(tx, meeting, &input, None, None))
                    .unwrap()
            })
            .collect();
        storage.assign_segments_speaker(meeting, &extra, "Kevin", None).unwrap();
        assert_eq!(storage.list_meeting_speakers(meeting).unwrap().len(), 2);
        assert!(storage
            .assign_segment_speaker(meeting, id, "Unknown Speaker", None)
            .is_err());
    }

    /// A manual assignment uses the selected person id, so it lands on the right
    /// one of two same-name people; the typed name is only a fallback, and an
    /// ambiguous one is refused rather than guessed.
    #[test]
    fn a_manual_assignment_honors_the_selected_person_id() {
        let dir = tempfile::tempdir().unwrap();
        let storage = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = storage.create_active_meeting("meeting", "assign", 0).unwrap();
        let first = storage.create_speaker("Kevin").unwrap();
        let second = storage.create_speaker("Kevin").unwrap();
        let line = |text: &str| {
            storage
                .transaction(|tx| {
                    Cluster::write_segment(
                        tx,
                        meeting,
                        &SegmentInput {
                            speaker_id: None,
                            start_ms: 0,
                            end_ms: 1,
                            text: text.into(),
                            chapter_title: None,
                            is_overlapping: false,
                        },
                        None,
                        None,
                    )
                })
                .unwrap()
        };

        let chosen = line("first line");
        storage.assign_segment_speaker(meeting, chosen, "Kevin", Some(second)).unwrap();
        let bound: i64 = storage
            .conn()
            .query_row("SELECT speaker_id FROM segments WHERE id = ?1", [chosen], |r| r.get(0))
            .unwrap();
        assert_eq!(bound, second);
        assert_ne!(bound, first);

        // Without a selected id, an ambiguous name is refused, not guessed.
        let leftover = line("second line");
        assert!(storage.assign_segment_speaker(meeting, leftover, "Kevin", None).is_err());
    }
}
