use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use specta::Type;

use super::{SegmentInput, StorageManager};

#[derive(Debug, Serialize, Type)]
pub struct MeetingSpeaker {
    pub cluster_key: String,
    pub side: String,
    pub display_index: i64,
    pub speaker_id: Option<i64>,
    pub name_source: Option<String>,
    pub display_name: String,
}

// Redirects always point directly to a survivor, including after chained merges.
const LOOKUP: &str = "SELECT c.cluster_key, c.side, c.display_index, c.speaker_id,
    c.name_source, COALESCE(p.name, 'Speaker ' || c.display_index)
    FROM meeting_speakers original
    JOIN meeting_speakers c ON c.meeting_id = original.meeting_id
      AND c.cluster_key = COALESCE(original.merged_into, original.cluster_key)
    LEFT JOIN speakers p ON p.id = c.speaker_id";

fn speaker_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MeetingSpeaker> {
    Ok(MeetingSpeaker {
        cluster_key: row.get(0)?, side: row.get(1)?, display_index: row.get(2)?,
        speaker_id: row.get(3)?, name_source: row.get(4)?, display_name: row.get(5)?,
    })
}

pub(crate) struct Cluster;

impl Cluster {
    pub(super) fn lookup(conn: &Connection, meeting: i64, key: &str) -> Result<MeetingSpeaker> {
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
                WHERE meeting_id=?1 AND id=:id", rusqlite::params_from_iter(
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

    pub fn rename_meeting_speaker(&self, meeting: i64, key: &str, name: &str) -> Result<()> {
        let name = name.trim();
        ensure!(!name.is_empty() && name != super::UNKNOWN_SPEAKER, "choose a person's name");
        self.transaction(|tx| {
            let cluster = Cluster::lookup(tx, meeting, key)?;
            tx.execute("INSERT INTO speakers(name) VALUES (?1) ON CONFLICT(name) DO NOTHING", [name])?;
            tx.execute("UPDATE meeting_speakers SET speaker_id=(SELECT id FROM speakers WHERE name=?3),
                name_source='manual' WHERE meeting_id=?1 AND cluster_key=?2",
                params![meeting, cluster.cluster_key, name])?;
            sync_binding(tx, meeting, &cluster.cluster_key)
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
            tx.query_row("SELECT id FROM speakers WHERE id=?1", [into], |_| Ok(()))?;
            tx.execute("UPDATE segments SET speaker_id=?2 WHERE speaker_id=?1", params![from, into])?;
            tx.execute("UPDATE meeting_speakers SET speaker_id=?2 WHERE speaker_id=?1", params![from, into])?;
            ensure!(tx.execute("DELETE FROM speakers WHERE id=?1", [from])? == 1, "speaker {from} not found");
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
    if into.speaker_id.is_none() && from.speaker_id.is_some() {
        conn.execute("UPDATE meeting_speakers SET speaker_id=?3, name_source=?4
            WHERE meeting_id=?1 AND cluster_key=?2",
            params![meeting, into.cluster_key, from.speaker_id, from.name_source])?;
    }
    let keys = params![meeting, from.cluster_key, into.cluster_key];
    conn.execute("UPDATE meeting_speakers SET merged_into=?3, speaker_id=NULL, name_source=NULL
        WHERE meeting_id=?1 AND (cluster_key=?2 OR merged_into=?2)", keys)?;
    conn.execute("UPDATE segments SET cluster_key=?3 WHERE meeting_id=?1 AND cluster_key=?2", keys)?;
    sync_binding(conn, meeting, &into.cluster_key)
}
