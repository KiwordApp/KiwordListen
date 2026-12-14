use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Serialize;
use specta::Type;

use super::{naming, SegmentInput, StorageManager};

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
        conn.execute("INSERT INTO meeting_speakers (meeting_id, cluster_key, side, display_index)
            VALUES (?1, ?2, 'far', ?3) ON CONFLICT(meeting_id, cluster_key) DO NOTHING",
            params![meeting, key, index as i64])?;
        Self::lookup(conn, meeting, key)
    }

    /// Point a cluster at a person and relabel every row it already wrote.
    pub(crate) fn bind(
        conn: &Connection, meeting: i64, key: &str, person: i64, source: &str, score: Option<f64>,
    ) -> Result<()> {
        conn.execute("UPDATE meeting_speakers SET speaker_id=?3, name_source=?4, bound_score=?5
            WHERE meeting_id=?1 AND cluster_key=?2", params![meeting, key, person, source, score])?;
        sync_binding(conn, meeting, key)
    }

    /// Take a cluster's person away. `lock` records that a user did it, so the
    /// automatic naming leaves the cluster unknown from then on.
    pub(crate) fn unbind(conn: &Connection, meeting: i64, key: &str, lock: bool) -> Result<()> {
        conn.execute("UPDATE meeting_speakers SET speaker_id=NULL, bound_score=NULL,
            name_source=?3 WHERE meeting_id=?1 AND cluster_key=?2",
            params![meeting, key, lock.then_some("manual")])?;
        sync_binding(conn, meeting, key)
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
                start_ms=?5, end_ms=?6, text=?7, chapter_title=?8, is_overlapping=?9
                WHERE meeting_id=?1 AND id=?10", rusqlite::params_from_iter(
                    values.iter().copied().chain(std::iter::once(&id as &dyn rusqlite::ToSql))
                ))? == 1, "segment {id} not found");
            Ok(id)
        } else {
            conn.execute("INSERT INTO segments (meeting_id, speaker_id, speaker_label, cluster_key,
                start_ms, end_ms, text, chapter_title, is_overlapping)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)", values)?;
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

    /// Name a cluster after a person: an existing one when `name` is their name or alias,
    /// a new one otherwise. `uia_name` is the roster name the user picked as the
    /// candidate; when the person is called something else it becomes an alias, so the
    /// next meeting that shows that roster name lands on the same person.
    pub fn rename_meeting_speaker(
        &self, meeting: i64, key: &str, name: &str, uia_name: Option<&str>,
    ) -> Result<()> {
        let name = name.trim();
        ensure!(!name.is_empty() && name != super::UNKNOWN_SPEAKER, "choose a person's name");
        self.transaction(|tx| {
            let cluster = Cluster::lookup(tx, meeting, key)?;
            let person = naming::person_for_name(tx, name)?;
            Cluster::bind(tx, meeting, &cluster.cluster_key, person, "manual", None)?;
            if let Some(uia) = uia_name {
                naming::record_name(tx, person, uia, "uia")?;
            }
            Ok(())
        })
    }

    /// Accept an automatic name as it is; the automatic naming never touches it again.
    pub fn confirm_meeting_speaker(&self, meeting: i64, key: &str) -> Result<()> {
        self.transaction(|tx| {
            let cluster = Cluster::lookup(tx, meeting, key)?;
            ensure!(cluster.speaker_id.is_some(), "{} has no name to confirm", cluster.display_name);
            tx.execute("UPDATE meeting_speakers SET name_source='manual', bound_score=NULL
                WHERE meeting_id=?1 AND cluster_key=?2", params![meeting, cluster.cluster_key])?;
            Ok(())
        })
    }

    /// Set a cluster back to "Speaker N" and keep the automatic naming away from it.
    pub fn clear_meeting_speaker(&self, meeting: i64, key: &str) -> Result<()> {
        self.transaction(|tx| {
            let cluster = Cluster::lookup(tx, meeting, key)?;
            Cluster::unbind(tx, meeting, &cluster.cluster_key, true)
        })
    }

    pub fn merge_meeting_speakers(&self, meeting: i64, from: &str, into: &str) -> Result<()> {
        self.transaction(|tx| merge_keys(tx, meeting, from, into))
    }

    pub(crate) fn rewrite_cluster_keys(&self, meeting: i64, rewrites: &[(String, String, usize)]) -> Result<()> {
        self.transaction(|tx| {
            for (from, into, index) in rewrites {
                // The engine may merge a key before it ever appeared in a final line.
                let from_index = from.strip_prefix('s').context("invalid cluster key")?.parse::<usize>()? + 1;
                Cluster::ensure(tx, meeting, from, from_index)?;
                Cluster::ensure(tx, meeting, into, *index)?;
                merge_keys(tx, meeting, from, into)?;
            }
            Ok(())
        })
    }

    pub(crate) fn speaker_meetings(&self, id: i64) -> Result<Vec<i64>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare("SELECT meeting_id FROM segments WHERE speaker_id=?1
            UNION SELECT meeting_id FROM meeting_speakers WHERE speaker_id=?1")?;
        let ids = stmt.query_map([id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    pub fn merge_speakers(&self, from: i64, into: i64) -> Result<()> {
        ensure!(from != into && from != self.unknown_speaker_id && into != self.unknown_speaker_id,
            "choose two different people");
        self.transaction(|tx| {
            tx.query_row("SELECT id FROM people WHERE id=?1", [into], |_| Ok(()))?;
            let from_name: String = tx
                .query_row("SELECT name FROM people WHERE id=?1", [from], |r| r.get(0))
                .with_context(|| format!("speaker {from} not found"))?;
            tx.execute("UPDATE segments SET speaker_id=?2 WHERE speaker_id=?1", params![from, into])?;
            tx.execute("UPDATE meeting_speakers SET speaker_id=?2 WHERE speaker_id=?1", params![from, into])?;
            tx.execute("UPDATE person_identifiers SET person_id=?2 WHERE person_id=?1", params![from, into])?;
            // Participation moves too, so a meeting the folded person only sat in silently
            // still lists the survivor. A meeting both were in keeps one row (OR IGNORE).
            tx.execute("UPDATE OR IGNORE meeting_participants SET person_id=?2 WHERE person_id=?1", params![from, into])?;
            ensure!(tx.execute("DELETE FROM people WHERE id=?1", [from])? == 1, "speaker {from} not found");
            // The merged name keeps resolving: a later meeting that shows it lands on the survivor.
            naming::record_name(tx, into, &from_name, "manual")?;
            Ok(())
        })
    }
}

fn sync_binding(conn: &Connection, meeting: i64, key: &str) -> Result<()> {
    let c = Cluster::lookup(conn, meeting, key)?;
    let label = c.speaker_id.is_none().then_some(&c.display_name);
    conn.execute("UPDATE segments SET speaker_id=?3, speaker_label=?4
        WHERE meeting_id=?1 AND cluster_key=?2", params![meeting, key, c.speaker_id, label])?;
    Ok(())
}

fn merge_keys(conn: &Connection, meeting: i64, from: &str, into: &str) -> Result<()> {
    let from = Cluster::lookup(conn, meeting, from)?;
    let into = Cluster::lookup(conn, meeting, into)?;
    if from.cluster_key == into.cluster_key {
        return Ok(());
    }
    // The survivor keeps its own person, except that a person's choice beats a guess.
    let takes_over = from.speaker_id.is_some()
        && (into.speaker_id.is_none()
            || (into.name_source.as_deref() == Some("uia") && from.name_source.as_deref() == Some("manual")));
    if takes_over {
        conn.execute("UPDATE meeting_speakers SET speaker_id=?3, name_source=?4, bound_score=?5
            WHERE meeting_id=?1 AND cluster_key=?2",
            params![meeting, into.cluster_key, from.speaker_id, from.name_source, from.bound_score])?;
    }
    let keys = params![meeting, from.cluster_key, into.cluster_key];
    conn.execute("UPDATE meeting_speakers SET merged_into=?3, speaker_id=NULL, name_source=NULL,
        bound_score=NULL WHERE meeting_id=?1 AND (cluster_key=?2 OR merged_into=?2)", keys)?;
    conn.execute("UPDATE segments SET cluster_key=?3 WHERE meeting_id=?1 AND cluster_key=?2", keys)?;
    sync_binding(conn, meeting, &into.cluster_key)
}
