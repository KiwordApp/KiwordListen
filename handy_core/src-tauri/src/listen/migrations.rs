//! Versioned schema migrations for `listen.db` (change
//! `add-sync-ready-data-model`).
//!
//! Before this change `listen.db` was initialized from a single baseline
//! schema with no version stamp. From here on `PRAGMA user_version` tracks
//! the schema version, and opening a database distinguishes:
//!
//! - an empty file: created directly at the latest baseline in one
//!   transaction, so fresh installs never replay old migrations;
//! - a supported version-0 database (the previous baseline): upgraded one
//!   version at a time, each version in its own transaction that re-checks
//!   the version under the write lock — a crash or failure rolls the step
//!   back and the next launch resumes where it stopped;
//! - a database newer than this build supports: rejected instead of opened.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use sha2::Digest;

use crate::listen::storage::BASELINE_SCHEMA_SQL;

/// One migration step: upgrades a database at version `index` (its position
/// in [`MIGRATIONS`]) to `index + 1`. `data_dir` is the directory holding
/// `listen.db`, so a step may move files together with the schema change
/// (the v2 file migration).
type MigrationStep = fn(&Connection, &Path) -> Result<()>;

/// Registered migrations in order: entry `i` upgrades version `i` to
/// version `i + 1`. The latest supported schema version is therefore
/// [`LATEST_VERSION`].
static MIGRATIONS: &[MigrationStep] = &[migrate_to_v1, migrate_to_v2];

/// The newest schema version this build can read and write.
pub(crate) const LATEST_VERSION: i64 = MIGRATIONS.len() as i64;

/// Bring an opened connection to [`LATEST_VERSION`]: stamp the latest
/// baseline into an empty database, or apply pending migrations to an
/// existing one.
pub(crate) fn run(conn: &Connection, data_dir: &Path) -> Result<()> {
    let current = user_version(conn)?;
    if current > LATEST_VERSION {
        bail!(
            "listen.db uses schema v{current}, newer than this build's v{LATEST_VERSION}; \
             update the app or restore a backup instead of opening it"
        );
    }
    if is_empty(conn)? {
        // Fresh database: schema and version stamp commit together so a
        // crash mid-way cannot leave a half-built database that looks
        // initialized.
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(BASELINE_SCHEMA_SQL)
            .context("initialize listen db")?;
        set_user_version(&tx, LATEST_VERSION)?;
        tx.commit().context("commit fresh listen db")?;
        return Ok(());
    }
    upgrade(conn, data_dir, MIGRATIONS, current)?;
    // Even a database already at the latest version may carry deletion rows
    // left behind by a crash after a commit; finish those first (design:
    // post-commit cleanup runs at startup, even at the latest version).
    remove_pending_deletions(conn, data_dir);
    Ok(())
}

/// Apply `steps` to an existing database, starting at version `current`.
/// Separated from [`run`] so tests can drive rollback and resume with
/// controlled steps.
fn upgrade(
    conn: &Connection,
    data_dir: &Path,
    steps: &[MigrationStep],
    current: i64,
) -> Result<()> {
    ensure!(
        current <= steps.len() as i64,
        "listen.db uses schema v{current}, newer than this build's v{}",
        steps.len()
    );
    for (from, step) in steps.iter().enumerate().skip(current as usize) {
        let to = from as i64 + 1;
        // A step that rebuilds tables must run with foreign keys off
        // (SQLite's ALTER TABLE procedure). The pragma is a no-op inside a
        // transaction, so it is toggled around the whole version and
        // referential integrity is verified before the guard comes back on.
        conn.pragma_update(None, "foreign_keys", false)?;
        // One transaction per version: DDL, backfill, integrity check and
        // the version stamp commit together or not at all (design:
        // initialization and migrations).
        let tx = conn.unchecked_transaction()?;
        // Re-check under the write lock: another process may have migrated
        // the database while this one was opening it.
        let inside = user_version(&tx)?;
        ensure!(
            inside == from as i64,
            "listen.db moved from v{from} to v{inside} while opening"
        );
        step(&tx, data_dir).with_context(|| format!("migrate listen db v{from} -> v{to}"))?;
        // Certify referential integrity while the version transaction can
        // still roll the whole step back (design: check foreign keys before
        // commit).
        verify_foreign_keys(&tx)?;
        set_user_version(&tx, to)?;
        let check: String = tx
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .context("run integrity check")?;
        ensure!(check == "ok", "integrity check failed after v{to}: {check}");
        tx.commit().with_context(|| format!("commit listen db v{to}"))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        log::info!("migrated listen db to schema v{to}");
    }
    Ok(())
}

/// Reject any dangling reference left behind by a rebuild, inside the version
/// transaction so a single violation rolls the whole step back (design:
/// check foreign keys before commit).
fn verify_foreign_keys(conn: &Connection) -> Result<()> {
    let mut stmt = conn
        .prepare("PRAGMA foreign_key_check")
        .context("prepare foreign_key_check")?;
    let violation: Option<String> = stmt
        .query_row([], |row| {
            Ok(format!(
                "{} row {} references a missing parent",
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?
            ))
        })
        .optional()
        .context("run foreign_key_check")?;
    ensure!(
        violation.is_none(),
        "foreign key violations after migration: {}",
        violation.unwrap_or_default()
    );
    Ok(())
}

/// The wall clock in epoch milliseconds, the unit every time column uses.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// SQL expression producing a fresh UUIDv4 string per row, evaluated once by
/// the backfill INSERT and stored — identities never change afterwards.
pub(crate) const UUID_V4_SQL: &str = "lower(hex(randomblob(4))) || '-' || lower(hex(randomblob(2))) \
     || '-4' || substr(lower(hex(randomblob(2))), 2) \
     || '-' || substr('89ab', abs(random()) % 4 + 1, 1) || substr(lower(hex(randomblob(2))), 2) \
     || '-' || lower(hex(randomblob(6)))";

/// v1: stable identity, revision tracking, device provenance, lifecycle and
/// pipeline state, the logical file manifest and the file-cleanup backlog.
///
/// Every table that gains a `uuid` column is rebuilt instead of altered:
/// SQLite cannot add a NOT NULL column without a constant default, and the
/// spec requires NULL and duplicate uuid writes to fail at the database
/// level. The backfill keeps original ids and keys, reuses existing time
/// columns where present (`companies`, `voice_profile_prototypes`) and
/// derives the rest from the owning meeting or the migration clock. Index
/// names are schema-global in SQLite: an index the old table still owns
/// cannot be created on the rebuilt one, so indexes are created only after
/// the old table is dropped and the rebuild renamed into place.
fn migrate_to_v1(conn: &Connection, _data_dir: &Path) -> Result<()> {
    let now = now_ms();
    conn.execute_batch(&format!(
        r#"-- Views that reference rebuilt tables must go first: once their
-- base table is dropped they are broken, and the later table rename
-- re-parses the whole schema and would fail on them.
DROP VIEW IF EXISTS resolved_listen_segments;
DROP VIEW IF EXISTS resolved_tasks;

-- devices: installs that have written to this database. Empty at
-- migration time; the current install registers itself at startup.
CREATE TABLE devices (
    device_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    last_seen INTEGER NOT NULL
);

-- meetings: identity, revision tracking, device provenance, lifecycle and
-- pipeline state. Historical meetings are over by definition, so lifecycle
-- backfills to 'ended'; pipeline state follows the surviving evidence
-- (transcript beats audio beats nothing). Device columns and the tombstone
-- stay NULL: history never invents provenance (spec: history is never
-- backfilled).
CREATE TABLE meetings_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    mode TEXT NOT NULL,
    title TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    user_scratchpad TEXT,
    enhanced_summary TEXT,
    calendar_event_id TEXT,
    folder_id INTEGER REFERENCES entities(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    origin_device_id TEXT REFERENCES devices(device_id),
    recording_device_id TEXT REFERENCES devices(device_id),
    transcription_device_id TEXT REFERENCES devices(device_id),
    lifecycle TEXT NOT NULL DEFAULT 'ended'
        CHECK (lifecycle IN ('scheduled', 'recording', 'ended')),
    pipeline_state TEXT NOT NULL DEFAULT 'none'
        CHECK (pipeline_state IN ('none', 'audio_ready', 'transcribing', 'transcribed', 'agent_done')),
    deleted_at INTEGER,
    sync_version INTEGER NOT NULL DEFAULT 1,
    dirty INTEGER NOT NULL DEFAULT 1 CHECK (dirty IN (0, 1)),
    remote_version TEXT,
    CHECK (pipeline_state <> 'transcribing' OR transcription_device_id IS NOT NULL)
);
INSERT INTO meetings_v1 (
    id, uuid, mode, title, started_at, ended_at, user_scratchpad, enhanced_summary,
    calendar_event_id, folder_id, created_at, updated_at, lifecycle, pipeline_state
)
SELECT id, {uuid}, mode, title, started_at, ended_at, user_scratchpad, enhanced_summary,
    calendar_event_id, folder_id, started_at, started_at, 'ended',
    CASE
        WHEN EXISTS (SELECT 1 FROM segments s WHERE s.meeting_id = meetings.id) THEN 'transcribed'
        WHEN EXISTS (SELECT 1 FROM listen_audio la WHERE la.meeting_id = meetings.id) THEN 'audio_ready'
        ELSE 'none'
    END
FROM meetings;
DROP TABLE meetings;
ALTER TABLE meetings_v1 RENAME TO meetings;

CREATE TABLE people_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'shared')),
    is_self INTEGER NOT NULL DEFAULT 0 CHECK (is_self IN (0, 1)),
    is_system INTEGER NOT NULL DEFAULT 0 CHECK (is_system IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO people_v1 (id, uuid, name, kind, is_self, is_system, created_at, updated_at)
SELECT id, {uuid}, name, kind, is_self, is_system, {now}, {now} FROM people;
DROP TABLE people;
ALTER TABLE people_v1 RENAME TO people;
CREATE UNIQUE INDEX idx_people_self ON people(is_self) WHERE is_self = 1;
CREATE UNIQUE INDEX idx_people_system ON people(is_system) WHERE is_system = 1;

-- companies already track their own timestamps; only identity is new.
CREATE TABLE companies_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    domain TEXT NOT NULL UNIQUE COLLATE NOCASE,
    name TEXT NOT NULL,
    notes TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO companies_v1 (id, uuid, domain, name, notes, created_at, updated_at)
SELECT id, {uuid}, domain, name, notes, created_at, updated_at FROM companies;
DROP TABLE companies;
ALTER TABLE companies_v1 RENAME TO companies;

CREATE TABLE voice_profile_prototypes_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    weight INTEGER NOT NULL CHECK (weight >= 0),
    updated_at INTEGER NOT NULL
);
INSERT INTO voice_profile_prototypes_v1 (id, uuid, person_id, model_id, centroid, weight, updated_at)
SELECT id, {uuid}, person_id, model_id, centroid, weight, updated_at FROM voice_profile_prototypes;
DROP TABLE voice_profile_prototypes;
ALTER TABLE voice_profile_prototypes_v1 RENAME TO voice_profile_prototypes;
CREATE INDEX idx_voice_profile_prototypes_person ON voice_profile_prototypes(person_id, model_id);

CREATE TABLE segments_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    speaker_id INTEGER REFERENCES people(id),
    speaker_label TEXT,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    text TEXT NOT NULL,
    chapter_title TEXT,
    is_overlapping BOOLEAN NOT NULL DEFAULT 0,
    cluster_key TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO segments_v1 (id, uuid, meeting_id, speaker_id, speaker_label, start_ms, end_ms,
    text, chapter_title, is_overlapping, cluster_key, created_at, updated_at)
SELECT s.id, {uuid}, s.meeting_id, s.speaker_id, s.speaker_label, s.start_ms, s.end_ms,
    s.text, s.chapter_title, s.is_overlapping, s.cluster_key,
    COALESCE(m.started_at, {now}), COALESCE(m.started_at, {now})
FROM segments s LEFT JOIN meetings m ON m.id = s.meeting_id;
DROP TABLE segments;
ALTER TABLE segments_v1 RENAME TO segments;
CREATE INDEX idx_segments_cluster ON segments(meeting_id, cluster_key);
CREATE INDEX idx_segments_speaker ON segments(speaker_id);
-- Dropping the old table dropped its FTS triggers with it; recreate them
-- and resync the external-content index from the rebuilt rows.
CREATE TRIGGER segments_fts_insert AFTER INSERT ON segments BEGIN
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER segments_fts_delete AFTER DELETE ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text)
    VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER segments_fts_update AFTER UPDATE OF text ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text)
    VALUES ('delete', old.id, old.text);
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;
INSERT INTO segments_fts(segments_fts) VALUES ('rebuild');

CREATE TABLE meeting_speakers_v1 (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster_key TEXT NOT NULL,
    uuid TEXT NOT NULL UNIQUE,
    side TEXT NOT NULL CHECK (side IN ('near', 'far')),
    display_index INTEGER NOT NULL CHECK (display_index > 0),
    speaker_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    name_source TEXT CHECK (name_source IN ('manual', 'uia', 'profile', 'retro')),
    bound_score REAL,
    merged_into TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (meeting_id, cluster_key),
    UNIQUE (meeting_id, display_index),
    FOREIGN KEY (meeting_id, merged_into) REFERENCES meeting_speakers(meeting_id, cluster_key)
);
INSERT INTO meeting_speakers_v1 (meeting_id, cluster_key, uuid, side, display_index, speaker_id,
    name_source, bound_score, merged_into, created_at, updated_at)
SELECT ms.meeting_id, ms.cluster_key, {uuid}, ms.side, ms.display_index, ms.speaker_id,
    ms.name_source, ms.bound_score, ms.merged_into,
    COALESCE(m.started_at, {now}), COALESCE(m.started_at, {now})
FROM meeting_speakers ms LEFT JOIN meetings m ON m.id = ms.meeting_id;
DROP TABLE meeting_speakers;
ALTER TABLE meeting_speakers_v1 RENAME TO meeting_speakers;
CREATE INDEX idx_meeting_speakers_person ON meeting_speakers(speaker_id);

-- Centroids keep their (meeting_id, cluster_key) key: their stable identity
-- is the owning meeting_speakers row's uuid. Drop orphans whose cluster is
-- gone — they are dead voiceprints with no owner to resolve to.
DELETE FROM meeting_speaker_centroids
WHERE NOT EXISTS (
    SELECT 1 FROM meeting_speakers ms
    WHERE ms.meeting_id = meeting_speaker_centroids.meeting_id
      AND ms.cluster_key = meeting_speaker_centroids.cluster_key
);

CREATE TABLE meeting_mic_spans_v1 (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    is_self INTEGER NOT NULL DEFAULT 0,
    uuid TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO meeting_mic_spans_v1 (meeting_id, name, start_ms, end_ms, is_self, uuid, created_at, updated_at)
SELECT ms.meeting_id, ms.name, ms.start_ms, ms.end_ms, ms.is_self, {uuid},
    COALESCE(m.started_at, {now}), COALESCE(m.started_at, {now})
FROM meeting_mic_spans ms LEFT JOIN meetings m ON m.id = ms.meeting_id;
DROP TABLE meeting_mic_spans;
ALTER TABLE meeting_mic_spans_v1 RENAME TO meeting_mic_spans;
CREATE INDEX idx_meeting_mic_spans_meeting ON meeting_mic_spans(meeting_id);

CREATE TABLE meeting_participants_v1 (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    uuid TEXT NOT NULL UNIQUE,
    role TEXT CHECK (role IN ('organizer', 'attendee')),
    spoke INTEGER NOT NULL DEFAULT 0 CHECK (spoke IN (0, 1)),
    source TEXT NOT NULL CHECK (source IN ('roster', 'voice', 'calendar', 'manual')),
    first_seen_ms INTEGER,
    last_seen_ms INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (meeting_id, person_id)
);
INSERT INTO meeting_participants_v1 (meeting_id, person_id, uuid, role, spoke, source,
    first_seen_ms, last_seen_ms, created_at, updated_at)
SELECT mp.meeting_id, mp.person_id, {uuid}, mp.role, mp.spoke, mp.source,
    mp.first_seen_ms, mp.last_seen_ms,
    COALESCE(mp.first_seen_ms, m.started_at, {now}), COALESCE(mp.last_seen_ms, {now})
FROM meeting_participants mp LEFT JOIN meetings m ON m.id = mp.meeting_id;
DROP TABLE meeting_participants;
ALTER TABLE meeting_participants_v1 RENAME TO meeting_participants;
CREATE INDEX idx_meeting_participants_person ON meeting_participants(person_id);

CREATE TABLE tasks_v1 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    item_key TEXT NOT NULL,
    text TEXT NOT NULL,
    assignee_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    assignee_cluster_key TEXT,
    assignee_text TEXT,
    requester_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    requester_cluster_key TEXT,
    requester_text TEXT,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'done')),
    due_at INTEGER,
    position INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (meeting_id, item_key)
);
INSERT INTO tasks_v1 (id, uuid, meeting_id, item_key, text, assignee_id, assignee_cluster_key,
    assignee_text, requester_id, requester_cluster_key, requester_text, status, due_at, position,
    created_at, updated_at)
SELECT id, {uuid}, meeting_id, item_key, text, assignee_id, assignee_cluster_key,
    assignee_text, requester_id, requester_cluster_key, requester_text, status, due_at, position,
    {now}, {now}
FROM tasks;
DROP TABLE tasks;
ALTER TABLE tasks_v1 RENAME TO tasks;
CREATE INDEX idx_tasks_assignee ON tasks(assignee_id, status);
CREATE INDEX idx_tasks_requester ON tasks(requester_id, status);

CREATE TABLE listen_audio_v1 (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    uuid TEXT NOT NULL UNIQUE,
    path TEXT NOT NULL,
    codec TEXT NOT NULL,
    sample_rate INTEGER NOT NULL,
    channels INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO listen_audio_v1 (meeting_id, uuid, path, codec, sample_rate, channels, duration_ms,
    bytes, created_at, updated_at)
SELECT meeting_id, {uuid}, path, codec, sample_rate, channels, duration_ms, bytes,
    created_at, created_at
FROM listen_audio;
DROP TABLE listen_audio;
ALTER TABLE listen_audio_v1 RENAME TO listen_audio;

CREATE TABLE segment_highlights_v1 (
    segment_id INTEGER PRIMARY KEY REFERENCES segments(id) ON DELETE CASCADE,
    uuid TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
INSERT INTO segment_highlights_v1 (segment_id, uuid, created_at, updated_at)
SELECT segment_id, {uuid}, created_at, created_at FROM segment_highlights;
DROP TABLE segment_highlights;
ALTER TABLE segment_highlights_v1 RENAME TO segment_highlights;

-- meeting_files: the logical file manifest, one row per file the meeting
-- owns regardless of whether a local copy is cached. History is NOT
-- backfilled here: files missing before the upgrade have no digest and must
-- not pretend to be complete (v2 migrates the files that exist).
CREATE TABLE meeting_files (
    uuid TEXT PRIMARY KEY,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('recording', 'attachment')),
    relative_path TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    sha256 TEXT,
    duration_ms INTEGER,
    mime_type TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (meeting_id, kind, relative_path)
);

-- pending_file_deletions: files queued for physical removal, scoped by the
-- meeting's uuid and the deletion revision that queued them, so cleanup
-- survives crashes and retries only what is still pending.
CREATE TABLE pending_file_deletions (
    meeting_uuid TEXT NOT NULL,
    revision INTEGER NOT NULL,
    relative_path TEXT NOT NULL,
    PRIMARY KEY (meeting_uuid, revision, relative_path)
);

-- Restore the resolved views over the rebuilt tables, verbatim from the
-- baseline so both paths produce the same schema.
CREATE VIEW resolved_listen_segments AS
SELECT s.id, s.meeting_id, s.start_ms, s.end_ms, s.text, s.chapter_title, s.is_overlapping,
       CASE WHEN c.cluster_key IS NULL THEN u.name
            ELSE COALESCE(p.name, 'Speaker ' || c.display_index) END AS speaker_name,
       CASE WHEN c.cluster_key IS NULL THEN s.speaker_label END AS legacy_label
FROM segments s
LEFT JOIN meeting_speakers c ON c.meeting_id = s.meeting_id AND c.cluster_key = s.cluster_key
LEFT JOIN people p ON p.id = c.speaker_id
LEFT JOIN people u ON u.id = s.speaker_id;
CREATE VIEW resolved_tasks AS
SELECT t.id, t.meeting_id, t.text, t.status, t.due_at, t.position, t.assignee_text,
       t.requester_text,
       COALESCE(t.assignee_id, ac.speaker_id) AS assignee_person_id,
       COALESCE(ap.name, acp.name, 'Speaker ' || ac.display_index, t.assignee_text) AS assignee_name,
       COALESCE(t.requester_id, rc.speaker_id) AS requester_person_id,
       COALESCE(rp.name, rcp.name, 'Speaker ' || rc.display_index, t.requester_text) AS requester_name
FROM tasks t
-- Tombstoned meetings drop out of every task view (task 4.2).
JOIN meetings m ON m.id = t.meeting_id AND m.deleted_at IS NULL
LEFT JOIN people ap ON ap.id = t.assignee_id
LEFT JOIN meeting_speakers ao ON ao.meeting_id = t.meeting_id AND ao.cluster_key = t.assignee_cluster_key
LEFT JOIN meeting_speakers ac ON ac.meeting_id = ao.meeting_id AND ac.cluster_key = COALESCE(ao.merged_into, ao.cluster_key)
LEFT JOIN people acp ON acp.id = ac.speaker_id
LEFT JOIN people rp ON rp.id = t.requester_id
LEFT JOIN meeting_speakers ro ON ro.meeting_id = t.meeting_id AND ro.cluster_key = t.requester_cluster_key
LEFT JOIN meeting_speakers rc ON rc.meeting_id = ro.meeting_id AND rc.cluster_key = COALESCE(ro.merged_into, ro.cluster_key)
LEFT JOIN people rcp ON rcp.id = rc.speaker_id;
"#,
        uuid = UUID_V4_SQL,
        now = now,
    ))
    .context("migrate listen db to v1")?;
    Ok(())
}

/// One recording row with the v1 identity needed to build its deterministic
/// target (`meeting-{uuid}.{ext}`) and manifest entry.
struct SourceRecording {
    meeting_id: i64,
    meeting_uuid: String,
    sync_version: i64,
    path: String,
    codec: String,
    duration_ms: i64,
    created_at: i64,
    updated_at: i64,
}

/// One meeting row with the identity and notes the attachment migration
/// needs.
struct SourceMeeting {
    id: i64,
    uuid: String,
    sync_version: i64,
    scratchpad: Option<String>,
}

/// v2: re-key existing files under the v1 identities and backfill the
/// logical file manifest from what is actually on disk (design: the v2 file
/// migration).
///
/// Recordings move to `listen_audio/meeting-{uuid}.{ext}`, the legacy
/// `attachments/{meeting_id}/` directories move to
/// `attachments/{meeting_uuid}/`, and the note references the attachment
/// parser recognizes follow them:
///
/// 1. targets are built deterministically from the committed v1 identity;
///    files missing before the upgrade only get a diagnostic — their
///    references stay and no manifest entry fakes completeness;
/// 2. copies are staged, verified for size and SHA-256, then published by
///    rename ([`publish_copy`]); an identical target is reused, a different
///    one stops the upgrade with both originals intact;
/// 3. path updates, manifest rows, rewritten references and the old-path
///    cleanup records all commit in the caller's version transaction;
/// 4. [`remove_pending_deletions`] physically removes the old copies after
///    that commit.
fn migrate_to_v2(conn: &Connection, data_dir: &Path) -> Result<()> {
    let now = now_ms();
    let audio_dir = data_dir.join("listen_audio");
    let attachments_dir = data_dir.join("attachments");

    // Collect before writing: rows stream while later updates touch the same
    // tables, and SQLite gives no guarantees about concurrent modification.
    let recordings: Vec<SourceRecording> = conn
        .prepare(
            "SELECT la.meeting_id, m.uuid, m.sync_version, la.path, la.codec, la.duration_ms,
                    la.created_at, la.updated_at
             FROM listen_audio la JOIN meetings m ON m.id = la.meeting_id",
        )?
        .query_map([], |row| {
            Ok(SourceRecording {
                meeting_id: row.get(0)?,
                meeting_uuid: row.get(1)?,
                sync_version: row.get(2)?,
                path: row.get(3)?,
                codec: row.get(4)?,
                duration_ms: row.get(5)?,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for r in &recordings {
        let old = Path::new(&r.path);
        if !old.is_file() {
            // Missing before the upgrade: keep the reference, never fake a
            // digest (design: no invented digest for a missing file).
            log::warn!(
                "migration v2: recording {} for meeting {} is missing; kept without a manifest entry",
                r.path,
                r.meeting_id
            );
            continue;
        }
        // Boundary: only recordings inside the data dir get a portable
        // manifest — the same rule save_audio applies to new recordings.
        let Ok(old_relative) = old.strip_prefix(data_dir) else {
            log::warn!(
                "migration v2: recording {} for meeting {} lives outside the data dir; \
                 kept without a manifest entry",
                r.path,
                r.meeting_id
            );
            continue;
        };
        let extension = old
            .extension()
            .map(|ext| ext.to_string_lossy().into_owned())
            .unwrap_or_else(|| "flac".to_owned());
        let new_name = format!("meeting-{}.{}", r.meeting_uuid, extension);
        let target = audio_dir.join(&new_name);
        let size = std::fs::metadata(old)?.len();
        let sha256 = sha256_file(old)?;
        publish_copy(old, &target, size, &sha256)?;

        // Path, manifest row and the queued removal of the old copy commit
        // together in the version transaction (design: one atomic commit).
        conn.execute(
            "UPDATE listen_audio SET path = ?1 WHERE meeting_id = ?2",
            rusqlite::params![target.to_string_lossy(), r.meeting_id],
        )?;
        conn.execute(
            &format!(
                "INSERT INTO meeting_files
                    (uuid, meeting_id, kind, relative_path, size_bytes, sha256, duration_ms,
                     mime_type, created_at, updated_at)
                 VALUES ({UUID_V4_SQL}, ?1, 'recording', ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
            ),
            rusqlite::params![
                r.meeting_id,
                format!("listen_audio/{new_name}"),
                size as i64,
                sha256,
                r.duration_ms,
                format!("audio/{}", r.codec),
                r.created_at,
                r.updated_at,
            ],
        )?;
        conn.execute(
            "INSERT INTO pending_file_deletions (meeting_uuid, revision, relative_path)
             VALUES (?1, ?2, ?3)",
            rusqlite::params![
                r.meeting_uuid,
                r.sync_version,
                old_relative.to_string_lossy().replace('\\', "/"),
            ],
        )?;
    }

    let meetings: Vec<SourceMeeting> = conn
        .prepare("SELECT id, uuid, sync_version, user_scratchpad FROM meetings")?
        .query_map([], |row| {
            Ok(SourceMeeting {
                id: row.get(0)?,
                uuid: row.get(1)?,
                sync_version: row.get(2)?,
                scratchpad: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    for m in &meetings {
        let legacy_dir = attachments_dir.join(m.id.to_string());
        let Ok(entries) = std::fs::read_dir(&legacy_dir) else {
            // No legacy attachment directory: nothing to move or rewrite.
            continue;
        };
        let mut migrated: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let old = entry.path();
            if !old.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let target = attachments_dir.join(&m.uuid).join(&name);
            let size = std::fs::metadata(&old)?.len();
            let sha256 = sha256_file(&old)?;
            publish_copy(&old, &target, size, &sha256)?;
            conn.execute(
                &format!(
                    "INSERT INTO meeting_files
                        (uuid, meeting_id, kind, relative_path, size_bytes, sha256, mime_type,
                         created_at, updated_at)
                     VALUES ({UUID_V4_SQL}, ?1, 'attachment', ?2, ?3, ?4, ?5, ?6, ?6)"
                ),
                rusqlite::params![
                    m.id,
                    format!("attachments/{}/{}", m.uuid, name),
                    size as i64,
                    sha256,
                    crate::listen::attachments::mime_type(&name),
                    now,
                ],
            )?;
            conn.execute(
                "INSERT INTO pending_file_deletions (meeting_uuid, revision, relative_path)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    m.uuid,
                    m.sync_version,
                    format!("attachments/{}/{}", m.id, name),
                ],
            )?;
            migrated.push(name);
        }
        if migrated.is_empty() {
            continue;
        }
        // Replace only the parser-recognized same-meeting targets whose files
        // just moved (design: only rewrite this meeting's attachment
        // targets).
        let Some(scratchpad) = &m.scratchpad else {
            continue;
        };
        let rewritten = rewrite_note_attachments(
            scratchpad,
            &format!("](attachments/{}/", m.id),
            &format!("](attachments/{}/", m.uuid),
            &migrated,
        );
        if rewritten != *scratchpad {
            conn.execute(
                "UPDATE meetings SET user_scratchpad = ?1 WHERE id = ?2",
                rusqlite::params![rewritten, m.id],
            )?;
        }
    }
    Ok(())
}

/// Physically remove the files whose removal a committed transaction queued
/// (the v2 file migration now, user deletions later) and consume their rows.
/// A failure keeps the row so the next startup retries (design: cleanup after
/// the commit).
/// Runs on every open, including databases already at the latest version, so
/// a crash between commit and cleanup heals itself.
pub(crate) fn remove_pending_deletions(conn: &Connection, data_dir: &Path) {
    let queued: Vec<(String, i64, String)> = match conn
        .prepare("SELECT meeting_uuid, revision, relative_path FROM pending_file_deletions")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into)
        }) {
        Ok(queued) => queued,
        Err(error) => {
            log::warn!("read pending file deletions: {error:#}");
            return;
        }
    };
    for (meeting_uuid, revision, relative) in queued {
        // Trust boundary: never execute a queued path leaving the data dir.
        if relative.split('/').any(|segment| segment == "..") {
            log::warn!("skip unsafe pending deletion path {relative}");
            continue;
        }
        let path = data_dir.join(&relative);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                log::warn!(
                    "deferred removal of {} failed, retrying on next launch: {error}",
                    path.display()
                );
                continue;
            }
        }
        // Consume the row only once the file is gone or never existed.
        if let Err(error) = conn.execute(
            "DELETE FROM pending_file_deletions
             WHERE meeting_uuid = ?1 AND revision = ?2 AND relative_path = ?3",
            rusqlite::params![meeting_uuid, revision, relative],
        ) {
            log::warn!("drop consumed deletion row for {relative}: {error:#}");
        }
    }
}

/// Stage a copy of `source` under a migration-owned `.migrate-tmp` suffix
/// beside `target`, verify the staged copy's size and SHA-256, then publish
/// it with a rename (design: stage, verify, then publish). A target that already
/// exists with identical content is reused; a different one is a hard stop
/// that keeps both originals, so the rolled-back upgrade can retry after the
/// conflict is resolved. Running out of space fails the staging copy the
/// same way: source files stay untouched until the caller's transaction
/// commits.
fn publish_copy(source: &Path, target: &Path, expected_size: u64, expected_sha: &str) -> Result<()> {
    if let Ok(meta) = std::fs::metadata(target) {
        ensure!(
            meta.is_file() && meta.len() == expected_size && sha256_file(target)? == expected_sha,
            "migration target {} already exists with different content; \
             resolve it and relaunch to retry",
            target.display()
        );
        return Ok(());
    }
    // The uuid-keyed destination directory does not exist yet on first move.
    let parent = target.parent().expect("target has a parent");
    std::fs::create_dir_all(parent).with_context(|| format!("prepare {}", parent.display()))?;
    let mut staged_name = target.file_name().expect("target has a file name").to_os_string();
    staged_name.push(".migrate-tmp");
    let staging = target.with_file_name(staged_name);
    let result = (|| -> Result<()> {
        std::fs::copy(source, &staging)
            .with_context(|| format!("stage {} -> {}", source.display(), staging.display()))?;
        let meta = std::fs::metadata(&staging)?;
        ensure!(
            meta.len() == expected_size && sha256_file(&staging)? == expected_sha,
            "staged copy of {} failed verification",
            source.display()
        );
        std::fs::rename(&staging, target)
            .with_context(|| format!("publish {}", target.display()))?;
        Ok(())
    })();
    if result.is_err() {
        // Reclaim only the staging file this migration owns; a leftover from
        // a crashed run is overwritten by the retry anyway.
        let _ = std::fs::remove_file(&staging);
    }
    result
}

/// Streaming SHA-256 of a file, hex-encoded — the same digest the manifest
/// stores (storage's copy is private; the migration stages and verifies with
/// its own).
fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
}

/// End of a link destination, matching the note attachment parser
/// (server/src/main.rs): whitespace or a Markdown/HTML closer.
fn is_reference_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']' | '}' | ',')
}

/// Rewrite the meeting-scoped attachment references in a note: every
/// `](attachments/{old_id}/...)` target whose file just moved to the
/// uuid-keyed directory becomes `](attachments/{uuid}/...)`. Plain text,
/// external links, other meetings' references and anything containing a
/// `..` segment are left untouched.
fn rewrite_note_attachments(
    note: &str,
    old_prefix: &str,
    new_prefix: &str,
    migrated: &[String],
) -> String {
    let mut rewritten = String::with_capacity(note.len());
    let mut rest = note;
    while let Some(at) = rest.find(old_prefix) {
        let name_start = at + old_prefix.len();
        let name_end = rest[name_start..]
            .find(is_reference_end)
            .map_or(rest.len(), |offset| name_start + offset);
        let name = &rest[name_start..name_end];
        let movable = normalized_name(name).is_some_and(|normalized| {
            migrated.iter().any(|moved| moved == &normalized)
        });
        if movable {
            rewritten.push_str(&rest[..at]);
            rewritten.push_str(new_prefix);
            rewritten.push_str(name);
            rest = &rest[name_end..];
        } else {
            // The file is missing (or the reference escapes the meeting
            // directory): keep the occurrence verbatim and keep scanning
            // after its prefix. Missing files were already diagnosed while
            // the directory was inventoried.
            rewritten.push_str(&rest[..name_start]);
            rest = &rest[name_start..];
        }
    }
    rewritten.push_str(rest);
    rewritten
}

/// Collapse `.` and empty path segments into a canonical form; `None` when a
/// `..` segment escapes the meeting directory.
fn normalized_name(name: &str) -> Option<String> {
    let mut path = String::new();
    for segment in name.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            _ => {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(segment);
            }
        }
    }
    Some(path)
}

fn user_version(conn: &Connection) -> Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .context("read user_version")
}

fn set_user_version(conn: &Connection, version: i64) -> Result<()> {
    // The version is a compile-time constant, never user input.
    conn.execute_batch(&format!("PRAGMA user_version = {version};"))
        .context("write user_version")
}

/// True when the database file holds no schema objects yet. Auto indexes
/// only exist alongside tables, so an untouched file counts zero.
fn is_empty(conn: &Connection) -> Result<bool> {
    let objects: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type IN ('table', 'index', 'view', 'trigger')",
            [],
            |row| row.get(0),
        )
        .context("inspect sqlite_master")?;
    Ok(objects == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn open_db(dir: &TempDir) -> Connection {
        let conn = Connection::open(dir.path().join("listen.db")).unwrap();
        conn.pragma_update(None, "foreign_keys", true).unwrap();
        conn
    }

    fn step_creates_a(conn: &Connection, _dir: &Path) -> Result<()> {
        // Not `IF NOT EXISTS`: re-running a committed step must fail loudly.
        conn.execute_batch("CREATE TABLE marker_a (id INTEGER PRIMARY KEY);")?;
        Ok(())
    }

    fn step_creates_b(conn: &Connection, _dir: &Path) -> Result<()> {
        conn.execute_batch("CREATE TABLE marker_b (id INTEGER PRIMARY KEY);")?;
        Ok(())
    }

    fn step_fails_halfway(conn: &Connection, _dir: &Path) -> Result<()> {
        conn.execute_batch(
            "CREATE TABLE marker_half (id INTEGER PRIMARY KEY);
             INSERT INTO no_such_table VALUES (1);",
        )?;
        Ok(())
    }

    fn user_version_of(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn run_initializes_an_empty_database_at_the_latest_baseline() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        run(&conn, dir.path()).unwrap();

        assert_eq!(user_version_of(&conn), LATEST_VERSION);
        // The baseline schema landed: the core tables exist.
        for table in ["meetings", "segments", "people", "listen_audio"] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(exists, "{table} should exist after fresh init");
        }
    }

    #[test]
    fn run_rejects_a_database_from_a_newer_schema() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        conn.execute_batch("CREATE TABLE something (id INTEGER PRIMARY KEY);").unwrap();
        let future = LATEST_VERSION + 1;
        conn.execute_batch(&format!("PRAGMA user_version = {future};")).unwrap();

        let error = run(&conn, dir.path()).unwrap_err();
        assert!(error.to_string().contains("newer than this build"));
    }

    #[test]
    fn upgrade_applies_each_version_in_its_own_transaction() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        conn.execute_batch("CREATE TABLE existing (id INTEGER PRIMARY KEY);").unwrap();

        upgrade(&conn, dir.path(), &[step_creates_a, step_creates_b], 0).unwrap();

        assert_eq!(user_version_of(&conn), 2);
        let table_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
                 AND name IN ('existing', 'marker_a', 'marker_b')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_count, 3);
    }

    #[test]
    fn upgrade_rolls_back_a_failed_version_but_keeps_earlier_commits() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        conn.execute_batch("CREATE TABLE existing (id INTEGER PRIMARY KEY);").unwrap();

        let error = upgrade(&conn, dir.path(), &[step_creates_a, step_fails_halfway], 0)
            .unwrap_err();

        assert!(error.to_string().contains("migrate listen db v1 -> v2"));
        // v1 committed before v2 failed: version and marker_a survive.
        assert_eq!(user_version_of(&conn), 1);
        let has_a: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'marker_a')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_a);
        // The failed step left nothing behind.
        let has_half: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'marker_half')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!has_half);
    }

    #[test]
    fn upgrade_resumes_after_a_restarted_migration() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        conn.execute_batch("CREATE TABLE existing (id INTEGER PRIMARY KEY);").unwrap();
        // Simulate a previous run that committed v1 and stopped before v2.
        upgrade(&conn, dir.path(), &[step_creates_a], 0).unwrap();
        assert_eq!(user_version_of(&conn), 1);

        // Reopening resumes at the committed version; the already applied
        // step must not run again (it would fail on its plain CREATE TABLE).
        upgrade(&conn, dir.path(), &[step_creates_a, step_creates_b], 1).unwrap();

        assert_eq!(user_version_of(&conn), 2);
        let has_b: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'marker_b')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_b);
    }

    #[test]
    fn upgrade_rejects_a_version_newer_than_the_step_list() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        conn.execute_batch("CREATE TABLE existing (id INTEGER PRIMARY KEY);").unwrap();

        let error = upgrade(&conn, dir.path(), &[step_creates_a], 5).unwrap_err();
        assert!(error.to_string().contains("newer than this build"));
    }

    /// The v0 schema this change starts from: the previous baseline, frozen
    /// here so updating [`BASELINE_SCHEMA_SQL`] later cannot silently
    /// invalidate these historical-upgrade tests. It is the complete v0
    /// baseline — tables, views, the seeded public-mail domains and the
    /// untouched agent-chat tables — so the equivalence test compares a
    /// faithful database, not a fixture subset.
    const V0_SCHEMA_SQL: &str = r#"
CREATE TABLE entities (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type TEXT NOT NULL CHECK (entity_type IN ('folder', 'person', 'company')),
    name TEXT NOT NULL,
    metadata TEXT,
    UNIQUE (entity_type, name)
);
CREATE TABLE meetings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    mode TEXT NOT NULL,
    title TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    user_scratchpad TEXT,
    enhanced_summary TEXT,
    calendar_event_id TEXT,
    folder_id INTEGER REFERENCES entities(id) ON DELETE SET NULL
);
CREATE TABLE people (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'shared')),
    is_self INTEGER NOT NULL DEFAULT 0 CHECK (is_self IN (0, 1)),
    is_system INTEGER NOT NULL DEFAULT 0 CHECK (is_system IN (0, 1))
);
CREATE UNIQUE INDEX idx_people_self ON people(is_self) WHERE is_self = 1;
CREATE UNIQUE INDEX idx_people_system ON people(is_system) WHERE is_system = 1;
CREATE TABLE voice_profile_prototypes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    weight INTEGER NOT NULL CHECK (weight >= 0),
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_voice_profile_prototypes_person ON voice_profile_prototypes(person_id, model_id);
CREATE TABLE segments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    speaker_id INTEGER REFERENCES people(id),
    speaker_label TEXT,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    text TEXT NOT NULL,
    chapter_title TEXT,
    is_overlapping BOOLEAN NOT NULL DEFAULT 0,
    cluster_key TEXT
);
CREATE INDEX idx_segments_cluster ON segments(meeting_id, cluster_key);
CREATE INDEX idx_segments_speaker ON segments(speaker_id);
CREATE VIRTUAL TABLE segments_fts USING fts5(text, content='segments', content_rowid='id');
CREATE TRIGGER segments_fts_insert AFTER INSERT ON segments BEGIN
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER segments_fts_delete AFTER DELETE ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text)
    VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER segments_fts_update AFTER UPDATE OF text ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text)
    VALUES ('delete', old.id, old.text);
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TABLE meeting_speakers (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster_key TEXT NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('near', 'far')),
    display_index INTEGER NOT NULL CHECK (display_index > 0),
    speaker_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    name_source TEXT CHECK (name_source IN ('manual', 'uia', 'profile', 'retro')),
    bound_score REAL,
    merged_into TEXT,
    PRIMARY KEY (meeting_id, cluster_key),
    UNIQUE (meeting_id, display_index),
    FOREIGN KEY (meeting_id, merged_into) REFERENCES meeting_speakers(meeting_id, cluster_key)
);
CREATE INDEX idx_meeting_speakers_person ON meeting_speakers(speaker_id);
CREATE TABLE meeting_speaker_centroids (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster_key TEXT NOT NULL,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    PRIMARY KEY (meeting_id, cluster_key)
);
CREATE INDEX idx_meeting_speaker_centroids_model ON meeting_speaker_centroids(model_id);
CREATE VIEW resolved_listen_segments AS
SELECT s.id, s.meeting_id, s.start_ms, s.end_ms, s.text, s.chapter_title, s.is_overlapping,
       CASE WHEN c.cluster_key IS NULL THEN u.name
            ELSE COALESCE(p.name, 'Speaker ' || c.display_index) END AS speaker_name,
       CASE WHEN c.cluster_key IS NULL THEN s.speaker_label END AS legacy_label
FROM segments s
LEFT JOIN meeting_speakers c ON c.meeting_id = s.meeting_id AND c.cluster_key = s.cluster_key
LEFT JOIN people p ON p.id = c.speaker_id
LEFT JOIN people u ON u.id = s.speaker_id;
CREATE TABLE meeting_mic_spans (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    is_self INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_meeting_mic_spans_meeting ON meeting_mic_spans(meeting_id);
CREATE TABLE person_identifiers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('name', 'email', 'phone', 'wechat', 'google_contact')),
    value TEXT NOT NULL COLLATE NOCASE,
    source TEXT NOT NULL CHECK (source IN ('manual', 'uia', 'google', 'calendar')),
    first_seen INTEGER NOT NULL,
    UNIQUE (kind, value),
    CHECK (kind <> 'email' OR (instr(value, '@') > 1 AND instr(value, '@') < length(value)))
);
CREATE INDEX idx_person_identifiers_person ON person_identifiers(person_id);
CREATE TABLE public_mail_domains (domain TEXT PRIMARY KEY);
INSERT OR IGNORE INTO public_mail_domains (domain) VALUES
    ('gmail.com'), ('googlemail.com'), ('outlook.com'), ('hotmail.com'), ('live.com'), ('msn.com'),
    ('yahoo.com'), ('icloud.com'), ('me.com'), ('proton.me'), ('protonmail.com'), ('qq.com'),
    ('foxmail.com'), ('163.com'), ('126.com'), ('yeah.net'), ('sina.com'), ('sohu.com'),
    ('139.com'), ('aliyun.com');
CREATE VIEW person_companies AS
SELECT i.person_id, lower(substr(i.value, instr(i.value, '@') + 1)) AS domain
FROM person_identifiers i
WHERE i.kind = 'email'
  AND lower(substr(i.value, instr(i.value, '@') + 1)) NOT IN (SELECT domain FROM public_mail_domains);
CREATE TABLE companies (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    domain TEXT NOT NULL UNIQUE COLLATE NOCASE,
    name TEXT NOT NULL,
    notes TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE meeting_participants (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    role TEXT CHECK (role IN ('organizer', 'attendee')),
    spoke INTEGER NOT NULL DEFAULT 0 CHECK (spoke IN (0, 1)),
    source TEXT NOT NULL CHECK (source IN ('roster', 'voice', 'calendar', 'manual')),
    first_seen_ms INTEGER,
    last_seen_ms INTEGER,
    PRIMARY KEY (meeting_id, person_id)
);
CREATE INDEX idx_meeting_participants_person ON meeting_participants(person_id);
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    item_key TEXT NOT NULL,
    text TEXT NOT NULL,
    assignee_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    assignee_cluster_key TEXT,
    assignee_text TEXT,
    requester_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    requester_cluster_key TEXT,
    requester_text TEXT,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'done')),
    due_at INTEGER,
    position INTEGER NOT NULL,
    UNIQUE (meeting_id, item_key)
);
CREATE INDEX idx_tasks_assignee ON tasks(assignee_id, status);
CREATE INDEX idx_tasks_requester ON tasks(requester_id, status);
CREATE VIEW resolved_tasks AS
SELECT t.id, t.meeting_id, t.text, t.status, t.due_at, t.position, t.assignee_text,
       t.requester_text,
       COALESCE(t.assignee_id, ac.speaker_id) AS assignee_person_id,
       COALESCE(ap.name, acp.name, 'Speaker ' || ac.display_index, t.assignee_text) AS assignee_name,
       COALESCE(t.requester_id, rc.speaker_id) AS requester_person_id,
       COALESCE(rp.name, rcp.name, 'Speaker ' || rc.display_index, t.requester_text) AS requester_name
FROM tasks t
-- Tombstoned meetings drop out of every task view (task 4.2).
JOIN meetings m ON m.id = t.meeting_id AND m.deleted_at IS NULL
LEFT JOIN people ap ON ap.id = t.assignee_id
LEFT JOIN meeting_speakers ao ON ao.meeting_id = t.meeting_id AND ao.cluster_key = t.assignee_cluster_key
LEFT JOIN meeting_speakers ac ON ac.meeting_id = ao.meeting_id AND ac.cluster_key = COALESCE(ao.merged_into, ao.cluster_key)
LEFT JOIN people acp ON acp.id = ac.speaker_id
LEFT JOIN people rp ON rp.id = t.requester_id
LEFT JOIN meeting_speakers ro ON ro.meeting_id = t.meeting_id AND ro.cluster_key = t.requester_cluster_key
LEFT JOIN meeting_speakers rc ON rc.meeting_id = ro.meeting_id AND rc.cluster_key = COALESCE(ro.merged_into, ro.cluster_key)
LEFT JOIN people rcp ON rcp.id = rc.speaker_id;
CREATE TABLE listen_audio (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    codec TEXT NOT NULL,
    sample_rate INTEGER NOT NULL,
    channels INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE segment_highlights (
    segment_id INTEGER PRIMARY KEY REFERENCES segments(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
CREATE TABLE agent_sessions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    cwd TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_agent TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0 CHECK (unread IN (0, 1))
);
CREATE TABLE agent_session_agents (
    session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    agent TEXT NOT NULL,
    transport TEXT NOT NULL,
    native_id TEXT,
    resume_cursor TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, agent)
);
CREATE TABLE agent_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    turn_id TEXT,
    agent TEXT NOT NULL,
    role TEXT NOT NULL,
    blocks_json TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX idx_agent_messages_session_seq ON agent_messages(session_id, seq);
"#;

    /// Populate a v0 database with one row per rebuilt table, chosen so each
    /// backfill branch is exercised: meeting 1 holds a transcript, meeting 2
    /// only audio, meeting 3 nothing; the owned cluster has a centroid while
    /// a cluster key with no speaker row leaves an orphan voiceprint.
    fn seed_v0_history(conn: &Connection) {
        conn.execute_batch(V0_SCHEMA_SQL).unwrap();
        conn.execute_batch(
            "INSERT INTO people (id, name, kind, is_self, is_system) VALUES
                 (1, 'Alice', 'person', 0, 0), (2, 'Bob', 'person', 0, 0);
             INSERT INTO companies (id, domain, name, notes, created_at, updated_at)
                 VALUES (1, 'example.com', 'Example', NULL, 100, 150);
             INSERT INTO voice_profile_prototypes (id, person_id, model_id, centroid, weight, updated_at)
                 VALUES (1, 1, 'model-a', x'0000803f', 10, 200);
             INSERT INTO meetings (id, mode, title, started_at, ended_at) VALUES
                 (1, 'meeting', 'Transcribed', 1000, 1100),
                 (2, 'meeting', 'Audio only', 2000, 2100),
                 (3, 'meeting', 'Empty', 3000, NULL);
             INSERT INTO segments (id, meeting_id, start_ms, end_ms, text) VALUES
                 (1, 1, 10, 20, 'hello world');
             INSERT INTO listen_audio (meeting_id, path, codec, sample_rate, channels,
                 duration_ms, bytes, created_at)
                 VALUES (2, 'a.wav', 'pcm', 16000, 1, 100, 1, 2500);
             INSERT INTO meeting_speakers (meeting_id, cluster_key, side, display_index) VALUES
                 (1, 'c1', 'near', 1);
             INSERT INTO meeting_speaker_centroids (meeting_id, cluster_key, model_id, centroid) VALUES
                 (1, 'c1', 'model-a', x'0000803f'),
                 (2, 'ghost', 'model-a', x'0000803f');
             INSERT INTO meeting_mic_spans (meeting_id, name, start_ms, end_ms, is_self) VALUES
                 (1, 'Alice', 10, 20, 1);
             INSERT INTO meeting_participants (meeting_id, person_id, spoke, source,
                 first_seen_ms, last_seen_ms) VALUES
                 (1, 1, 1, 'roster', 1100, 1200);
             INSERT INTO tasks (id, meeting_id, item_key, text, assignee_id, position) VALUES
                 (1, 1, 'k1', 'Do it', 1, 0);
             INSERT INTO segment_highlights (segment_id, created_at) VALUES (1, 1500);
             INSERT INTO person_identifiers (person_id, kind, value, source, first_seen) VALUES
                 (1, 'email', 'alice@example.com', 'manual', 100);",
        )
        .unwrap();
    }

    /// First cell of the first row of a scalar query.
    fn one<T: rusqlite::types::FromSql>(conn: &Connection, sql: &str) -> T {
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn v1_backfills_identity_time_state_and_drops_orphan_centroids() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        seed_v0_history(&conn);

        upgrade(&conn, dir.path(), &[migrate_to_v1], 0).unwrap();
        assert_eq!(user_version_of(&conn), 1);

        // Every rebuilt row carries exactly one fresh uuid, all distinct.
        for table in [
            "meetings",
            "people",
            "companies",
            "voice_profile_prototypes",
            "segments",
            "meeting_speakers",
            "meeting_mic_spans",
            "meeting_participants",
            "tasks",
            "listen_audio",
            "segment_highlights",
        ] {
            let (total, distinct): (i64, i64) = conn
                .query_row(
                    &format!("SELECT COUNT(*), COUNT(DISTINCT uuid) FROM {table}"),
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(total, distinct, "{table}: uuid must be present and unique");
        }

        // Meetings: lifecycle over, pipeline state follows the surviving
        // evidence, times from started_at, revision fields at their initial
        // values, provenance left empty for history.
        for (id, pipeline) in [(1, "transcribed"), (2, "audio_ready"), (3, "none")] {
            let (lifecycle, state, created, updated, sync_version, dirty, remote): (
                String,
                String,
                i64,
                i64,
                i64,
                i64,
                Option<String>,
            ) = conn
                .query_row(
                    "SELECT lifecycle, pipeline_state, created_at, updated_at, sync_version,
                            dirty, remote_version FROM meetings WHERE id = ?",
                    [id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(lifecycle, "ended", "meeting {id}");
            assert_eq!(state, pipeline, "meeting {id}");
            assert_eq!(created, id * 1000, "meeting {id} created_at");
            assert_eq!(updated, id * 1000, "meeting {id} updated_at");
            assert_eq!(sync_version, 1, "meeting {id}");
            assert_eq!(dirty, 1, "meeting {id}");
            assert_eq!(remote, None, "meeting {id}");
        }
        let provenance: Option<String> = conn
            .query_row(
                "SELECT MIN(origin_device_id || recording_device_id || transcription_device_id)
                 FROM meetings",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(provenance, None, "history keeps no device provenance");

        // Existing time columns are reused; derived ones follow their owner
        // (design: existing time columns are reused).
        let (company_created, company_updated): (i64, i64) = conn
            .query_row(
                "SELECT created_at, updated_at FROM companies WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((company_created, company_updated), (100, 150));
        let prototype_updated: i64 =
            one(&conn, "SELECT updated_at FROM voice_profile_prototypes WHERE id = 1");
        assert_eq!(prototype_updated, 200);
        let segment_created: i64 = one(&conn, "SELECT created_at FROM segments WHERE id = 1");
        assert_eq!(segment_created, 1000);
        let speaker_created: i64 =
            one(&conn, "SELECT created_at FROM meeting_speakers WHERE meeting_id = 1");
        assert_eq!(speaker_created, 1000);
        let (participant_created, participant_updated): (i64, i64) = conn
            .query_row(
                "SELECT created_at, updated_at FROM meeting_participants WHERE meeting_id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((participant_created, participant_updated), (1100, 1200));
        let audio_updated: i64 =
            one(&conn, "SELECT updated_at FROM listen_audio WHERE meeting_id = 2");
        assert_eq!(audio_updated, 2500);
        let highlight_updated: i64 =
            one(&conn, "SELECT updated_at FROM segment_highlights WHERE segment_id = 1");
        assert_eq!(highlight_updated, 1500);

        // Orphan voiceprints are gone; the owned one survives.
        assert_eq!(one::<i64>(&conn, "SELECT COUNT(*) FROM meeting_speaker_centroids"), 1);
        let kept: i64 = one(
            &conn,
            "SELECT COUNT(*) FROM meeting_speaker_centroids
             WHERE meeting_id = 1 AND cluster_key = 'c1'",
        );
        assert_eq!(kept, 1);

        // The manifest and cleanup backlog start empty (v2 backfills files).
        assert_eq!(one::<i64>(&conn, "SELECT COUNT(*) FROM meeting_files"), 0);
        assert_eq!(one::<i64>(&conn, "SELECT COUNT(*) FROM pending_file_deletions"), 0);

        // The FTS index was resynced and its recreated triggers keep it live.
        let hit: String = conn
            .query_row(
                "SELECT text FROM segments_fts WHERE segments_fts MATCH 'hello'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hit, "hello world");
        conn.execute(
            "INSERT INTO segments (meeting_id, uuid, start_ms, end_ms, text, created_at, updated_at)
             VALUES (1, 'zebra-segment', 30, 40, 'zebra query', 1000, 1000)",
            [],
        )
        .unwrap();
        let zebra: i64 =
            one(&conn, "SELECT COUNT(*) FROM segments_fts WHERE segments_fts MATCH 'zebra'");
        assert_eq!(zebra, 1);
    }

    #[test]
    fn v1_enforces_identity_and_state_constraints() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        seed_v0_history(&conn);
        upgrade(&conn, dir.path(), &[migrate_to_v1], 0).unwrap();

        // NULL and duplicate uuid writes fail at the database level (spec).
        let null_uuid = conn.execute(
            "INSERT INTO people (id, name, uuid, created_at, updated_at)
             VALUES (10, 'Eve', NULL, 1, 1)",
            [],
        );
        assert!(null_uuid.is_err(), "NULL uuid must be rejected");
        let duplicate = conn.execute(
            "INSERT INTO people (id, name, uuid, created_at, updated_at)
             SELECT 11, 'Eve 2', uuid, 1, 1 FROM people LIMIT 1",
            [],
        );
        assert!(duplicate.is_err(), "duplicate uuid must be rejected");

        // transcribing requires a responsible device.
        let no_device = conn.execute(
            "INSERT INTO meetings (uuid, mode, title, started_at, created_at, updated_at,
                 lifecycle, pipeline_state)
             VALUES ('live-no-device', 'meeting', 'Live', 4000, 4000, 4000, 'recording',
                 'transcribing')",
            [],
        );
        assert!(no_device.is_err(), "transcribing without a device must be rejected");
        conn.execute(
            "INSERT INTO devices (device_id, name, last_seen) VALUES ('dev-1', 'This laptop', 4000)",
            [],
        )
        .unwrap();
        let with_device = conn.execute(
            "INSERT INTO meetings (uuid, mode, title, started_at, created_at, updated_at,
                 lifecycle, pipeline_state, transcription_device_id)
             VALUES ('live-with-device', 'meeting', 'Live', 4000, 4000, 4000, 'recording',
                 'transcribing', 'dev-1')",
            [],
        );
        assert!(with_device.is_ok());
    }

    #[test]
    fn v1_rolls_back_when_a_dangling_reference_survives() {
        let dir = TempDir::new().unwrap();
        let conn = Connection::open(dir.path().join("listen.db")).unwrap();
        // Seeding plants a dangling reference on purpose, which a live FK
        // guard would reject before the migration ever sees it.
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.execute_batch(V0_SCHEMA_SQL).unwrap();
        // Plant corruption some v0 writes could leave behind: the highlight
        // points at a segment that does not exist. Migration must refuse to
        // certify this database as v1.
        conn.execute_batch(
            "INSERT INTO meetings (id, mode, title, started_at)
             VALUES (1, 'meeting', 'Broken', 1000);
             INSERT INTO segment_highlights (segment_id, created_at) VALUES (99, 1500);",
        )
        .unwrap();

        let error = upgrade(&conn, dir.path(), &[migrate_to_v1], 0).unwrap_err();
        assert!(error.to_string().contains("foreign key violations"), "{error}");

        // Nothing committed: version, schema and data are exactly as before.
        assert_eq!(user_version_of(&conn), 0);
        let uuid_column: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('meetings') WHERE name = 'uuid')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!uuid_column, "the rebuild must roll back with the transaction");
        let highlights: i64 = one(&conn, "SELECT COUNT(*) FROM segment_highlights");
        assert_eq!(highlights, 1);
    }

    /// Names of every schema object of one kind, with their defining SQL.
    /// Internal (`sqlite_%`) objects are skipped; FTS shadow tables stay in
    /// because both paths must expose identical structure for them too.
    fn schema_objects(conn: &Connection, kind: &str) -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT name, sql FROM sqlite_master
                 WHERE type = '{kind}' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name"
            ))
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    /// Column definitions as `(name, type, not_null, default, is_pk)`, in
    /// declared order — the same shape `pragma_table_info` exposes.
    fn table_columns(conn: &Connection, table: &str) -> Vec<(String, String, bool, Option<String>, bool)> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)? != 0,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, i64>(5)? != 0,
                ))
            })
            .unwrap();
        rows.map(|r| r.unwrap()).collect()
    }

    /// Indexes as `(name, unique, origin, partial)`, sorted by name.
    fn table_indexes(conn: &Connection, table: &str) -> Vec<(String, bool, String, bool)> {
        let mut stmt = conn.prepare(&format!("PRAGMA index_list({table})")).unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)? != 0,
                ))
            })
            .unwrap();
        let mut v: Vec<_> = rows.map(|r| r.unwrap()).collect();
        v.sort();
        v
    }

    /// Foreign keys as `(target, seq, from, to, on_update, on_delete)`,
    /// sorted so creation order differences never mask a real one.
    fn table_foreign_keys(conn: &Connection, table: &str) -> Vec<(String, i64, String, Option<String>, String, String)> {
        let mut stmt = conn.prepare(&format!("PRAGMA foreign_key_list({table})")).unwrap();
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .unwrap();
        let mut v: Vec<_> = rows.map(|r| r.unwrap()).collect();
        v.sort();
        v
    }

    /// Collapse a `sqlite_master.sql` definition into comparable words. The
    /// baseline writes `IF NOT EXISTS` and richer layout; migration steps
    /// do not — those wording differences are not schema differences.
    fn normalized_sql(sql: &str) -> String {
        sql.replace("IF NOT EXISTS", "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Every stored uuid across the v1 tables, in a stable order.
    fn all_uuids(conn: &Connection) -> Vec<String> {
        let mut out = Vec::new();
        for table in [
            "meetings",
            "people",
            "companies",
            "voice_profile_prototypes",
            "segments",
            "meeting_speakers",
            "meeting_mic_spans",
            "meeting_participants",
            "tasks",
            "listen_audio",
            "segment_highlights",
        ] {
            let mut stmt = conn.prepare(&format!("SELECT uuid FROM {table}")).unwrap();
            let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
            out.extend(rows.map(|r| r.unwrap()));
        }
        out.sort();
        out
    }

    /// The equivalence the baseline promises (spec: migrated history equals
    /// a fresh database): a
    /// database migrated from v0 and a database created fresh must expose
    /// the same tables, columns, NOT NULL flags, defaults, unique
    /// constraints, CHECKs, foreign keys, views, triggers and FTS wiring.
    #[test]
    fn v1_schema_matches_the_fresh_baseline() {
        // Historical path: a v0 database with rows in every rebuilt table,
        // migrated through the chain.
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        seed_v0_history(&conn);
        upgrade(&conn, dir.path(), MIGRATIONS, 0).unwrap();

        // Fresh path: the latest baseline applied to an empty database.
        let fresh_dir = TempDir::new().unwrap();
        let fresh = open_db(&fresh_dir);
        run(&fresh, fresh_dir.path()).unwrap();

        let migrated_tables: Vec<String> =
            schema_objects(&conn, "table").into_iter().map(|(n, _)| n).collect();
        let baseline_tables: Vec<String> =
            schema_objects(&fresh, "table").into_iter().map(|(n, _)| n).collect();
        assert_eq!(migrated_tables, baseline_tables, "table sets differ");

        for table in &migrated_tables {
            assert_eq!(
                table_columns(&conn, table),
                table_columns(&fresh, table),
                "columns of {table} differ"
            );
            assert_eq!(
                table_indexes(&conn, table),
                table_indexes(&fresh, table),
                "indexes of {table} differ"
            );
            assert_eq!(
                table_foreign_keys(&conn, table),
                table_foreign_keys(&fresh, table),
                "foreign keys of {table} differ"
            );
        }

        // Views and triggers keep their definitions; only the baseline's
        // `IF NOT EXISTS` wording may differ.
        for kind in ["view", "trigger"] {
            let migrated = schema_objects(&conn, kind);
            let baseline = schema_objects(&fresh, kind);
            assert_eq!(migrated.len(), baseline.len(), "{kind} count differs");
            for ((m_name, m_sql), (b_name, b_sql)) in migrated.into_iter().zip(baseline) {
                assert_eq!(m_name, b_name, "{kind} names differ");
                assert_eq!(
                    normalized_sql(&m_sql),
                    normalized_sql(&b_sql),
                    "{kind} {m_name} definition differs"
                );
            }
        }

        // CHECK and foreign-key enforcement behaves identically on both
        // paths: the same bad writes fail on a migrated and a fresh db.
        for db in [&conn, &fresh] {
            let bad_lifecycle = db.execute(
                "INSERT INTO meetings (uuid, mode, title, started_at, created_at, updated_at,
                     lifecycle)
                 VALUES ('bad', 'meeting', 't', 1, 1, 1, 'nonsense')",
                [],
            );
            assert!(bad_lifecycle.is_err(), "bad lifecycle must be rejected");
            let bad_state = db.execute(
                "INSERT INTO meetings (uuid, mode, title, started_at, created_at, updated_at,
                     lifecycle, pipeline_state)
                 VALUES ('bad', 'meeting', 't', 1, 1, 1, 'recording', 'transcribing')",
                [],
            );
            assert!(bad_state.is_err(), "transcribing without a device must be rejected");
            let dangling = db.execute(
                "INSERT INTO segments (uuid, meeting_id, start_ms, end_ms, text, created_at,
                     updated_at)
                 VALUES ('bad', 99999, 0, 1, 't', 1, 1)",
                [],
            );
            assert!(dangling.is_err(), "dangling meeting reference must be rejected");
        }
    }

    /// History keeps its original ids and row counts (spec: history data is
    /// preserved),
    /// and the restored views resolve references over the rebuilt tables.
    #[test]
    fn v1_preserves_original_ids_rows_and_view_resolution() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        seed_v0_history(&conn);
        upgrade(&conn, dir.path(), MIGRATIONS, 0).unwrap();

        // Every seeded row survived the rebuild, one id per table checked.
        for (table, expected) in [
            ("meetings", 3),
            ("people", 2),
            ("companies", 1),
            ("voice_profile_prototypes", 1),
            ("segments", 1),
            ("meeting_speakers", 1),
            ("meeting_speaker_centroids", 1),
            ("meeting_mic_spans", 1),
            ("meeting_participants", 1),
            ("tasks", 1),
            ("listen_audio", 1),
            ("segment_highlights", 1),
            ("person_identifiers", 1),
        ] {
            assert_eq!(
                one::<i64>(&conn, &format!("SELECT COUNT(*) FROM {table}")),
                expected,
                "row count of {table}"
            );
        }
        let meeting_ids: String = one(
            &conn,
            "SELECT group_concat(id) FROM (SELECT id FROM meetings ORDER BY id)",
        );
        assert_eq!(meeting_ids, "1,2,3", "original meeting ids");
        assert_eq!(one::<i64>(&conn, "SELECT id FROM segments"), 1, "original segment id");
        assert_eq!(one::<i64>(&conn, "SELECT id FROM tasks"), 1, "original task id");

        // resolved_tasks follows the person reference.
        let assignee: String = one(&conn, "SELECT assignee_name FROM resolved_tasks WHERE id = 1");
        assert_eq!(assignee, "Alice");

        // person_companies derives the company from the non-public domain.
        let domain: String = one(&conn, "SELECT domain FROM person_companies WHERE person_id = 1");
        assert_eq!(domain, "example.com");

        // The cluster branch of resolved_listen_segments works over the
        // rebuilt tables: an unbound cluster falls back to its display index.
        conn.execute(
            "INSERT INTO segments (uuid, meeting_id, start_ms, end_ms, text, created_at,
                 updated_at, cluster_key)
             VALUES ('viewed-segment', 1, 30, 40, 'cluster line', 1000, 1000, 'c1')",
            [],
        )
        .unwrap();
        let (speaker, legacy): (String, Option<String>) = conn
            .query_row(
                "SELECT speaker_name, legacy_label FROM resolved_listen_segments
                 WHERE id = 2",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(speaker, "Speaker 1");
        assert_eq!(legacy, None);
    }

    /// Restarting on an already migrated database must not touch identity:
    /// the same uuids come back (spec: stable uuids across a second
    /// startup).
    #[test]
    fn v1_uuids_survive_a_second_startup() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        seed_v0_history(&conn);
        upgrade(&conn, dir.path(), MIGRATIONS, 0).unwrap();

        let first = all_uuids(&conn);
        assert_eq!(first.len(), 14, "one uuid per seeded row");

        // Second startup: run() finds the latest version and does nothing.
        run(&conn, dir.path()).unwrap();

        assert_eq!(all_uuids(&conn), first, "uuids must be stable across restarts");
        let distinct: i64 = first.iter().cloned().collect::<std::collections::HashSet<_>>().len()
            as i64;
        assert_eq!(distinct, 14, "every uuid is globally distinct");
    }

    // ---- v2 file migration ----

    /// A database at v1 plus the real files the v2 migration moves: meeting
    /// 1 owns `attachments/1/photo.png` referenced from its scratchpad
    /// (next to a plain-text literal and an external link), meeting 2 owns
    /// the recording `listen_audio/legacy.flac`.
    fn seed_v1_with_files(dir: &TempDir) -> Connection {
        let conn = open_db(dir);
        seed_v0_history(&conn);
        upgrade(&conn, dir.path(), &[migrate_to_v1], 0).unwrap();

        let attachments = dir.path().join("attachments").join("1");
        std::fs::create_dir_all(&attachments).unwrap();
        std::fs::write(attachments.join("photo.png"), b"png-bytes").unwrap();
        let audio = dir.path().join("listen_audio");
        std::fs::create_dir_all(&audio).unwrap();
        std::fs::write(audio.join("legacy.flac"), b"flac-bytes").unwrap();

        // Point the seeded recording at the real file and give meeting 1
        // notes mixing the real attachment, a plain-text literal and an
        // external link.
        conn.execute(
            "UPDATE listen_audio SET path = ?1 WHERE meeting_id = 2",
            rusqlite::params![audio.join("legacy.flac").to_string_lossy()],
        )
        .unwrap();
        conn.execute(
            "UPDATE meetings SET user_scratchpad = ?1 WHERE id = 1",
            rusqlite::params![
                "![photo](attachments/1/photo.png)\nsee (attachments/1/gone.txt)\n![x](https://example.com/a.png)"
            ],
        )
        .unwrap();
        conn
    }

    fn meeting_uuid(conn: &Connection, id: i64) -> String {
        conn.query_row("SELECT uuid FROM meetings WHERE id = ?", [id], |row| row.get(0))
            .unwrap()
    }

    /// (sha256, size_bytes) of one manifest row, or `None` when absent.
    fn manifest_row(conn: &Connection, meeting_id: i64, relative: &str) -> Option<(String, i64)> {
        conn.query_row(
            "SELECT sha256, size_bytes FROM meeting_files
             WHERE meeting_id = ? AND relative_path = ?",
            rusqlite::params![meeting_id, relative],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn v2_moves_files_rewrites_notes_and_backfills_the_manifest() {
        let dir = TempDir::new().unwrap();
        let conn = seed_v1_with_files(&dir);

        // run() drives the whole flow, including the post-commit cleanup.
        run(&conn, dir.path()).unwrap();
        assert_eq!(user_version_of(&conn), LATEST_VERSION);

        let u1 = meeting_uuid(&conn, 1);
        let u2 = meeting_uuid(&conn, 2);

        // The real picture's reference followed it; the plain-text literal
        // (gone.txt never existed, so it never migrated) and the external
        // link stayed verbatim.
        assert_eq!(
            one::<String>(&conn, "SELECT user_scratchpad FROM meetings WHERE id = 1"),
            format!(
                "![photo](attachments/{u1}/photo.png)\n\
                 see (attachments/1/gone.txt)\n\
                 ![x](https://example.com/a.png)"
            )
        );

        // The picture now lives under the uuid directory with the same
        // bytes; the legacy copy was removed after the commit.
        let moved = dir.path().join("attachments").join(&u1).join("photo.png");
        assert_eq!(std::fs::read(&moved).unwrap(), b"png-bytes");
        assert!(!dir.path().join("attachments").join("1").join("photo.png").exists());

        let (sha, size) = manifest_row(&conn, 1, &format!("attachments/{u1}/photo.png")).unwrap();
        assert_eq!(size, 9);
        assert_eq!(sha, sha256_file(&moved).unwrap());
        let mime: String = one(
            &conn,
            &format!(
                "SELECT mime_type FROM meeting_files
                 WHERE meeting_id = 1 AND relative_path = 'attachments/{u1}/photo.png'"
            ),
        );
        assert_eq!(mime, "image/png");

        // The recording was re-keyed to the committed uuid name, its old
        // copy cleaned up and its manifest entry carries the real digest.
        let stored: String = one(&conn, "SELECT path FROM listen_audio WHERE meeting_id = 2");
        assert!(stored.ends_with(&format!("meeting-{u2}.flac")));
        assert_eq!(std::fs::read(&stored).unwrap(), b"flac-bytes");
        assert!(!dir.path().join("listen_audio").join("legacy.flac").exists());

        let (audio_sha, audio_size) =
            manifest_row(&conn, 2, &format!("listen_audio/meeting-{u2}.flac")).unwrap();
        assert_eq!(audio_size, 10);
        assert_eq!(audio_sha, sha256_file(Path::new(&stored)).unwrap());
        let audio_mime: String = one(
            &conn,
            &format!(
                "SELECT mime_type FROM meeting_files
                 WHERE meeting_id = 2 AND relative_path = 'listen_audio/meeting-{u2}.flac'"
            ),
        );
        assert_eq!(audio_mime, "audio/pcm");

        // Every queued removal was consumed by this startup.
        let pending: i64 = one(&conn, "SELECT COUNT(*) FROM pending_file_deletions");
        assert_eq!(pending, 0);
    }

    #[test]
    fn v2_reuses_an_identical_target_instead_of_failing() {
        let dir = TempDir::new().unwrap();
        let conn = seed_v1_with_files(&dir);
        let u1 = meeting_uuid(&conn, 1);

        // Someone already placed the same bytes at the deterministic target.
        let target = dir.path().join("attachments").join(&u1).join("photo.png");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"png-bytes").unwrap();

        run(&conn, dir.path()).unwrap();

        // The pre-existing copy was reused, not clobbered or duplicated.
        assert_eq!(std::fs::read(&target).unwrap(), b"png-bytes");
        assert!(manifest_row(&conn, 1, &format!("attachments/{u1}/photo.png")).is_some());
    }

    #[test]
    fn v2_stops_on_a_conflicting_target_and_keeps_both_originals() {
        let dir = TempDir::new().unwrap();
        let conn = seed_v1_with_files(&dir);
        let u1 = meeting_uuid(&conn, 1);
        let original_note =
            one::<String>(&conn, "SELECT user_scratchpad FROM meetings WHERE id = 1");

        // A different file already occupies the deterministic target.
        let target = dir.path().join("attachments").join(&u1).join("photo.png");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, b"different").unwrap();
        let old = dir.path().join("attachments").join("1").join("photo.png");

        let error = run(&conn, dir.path()).unwrap_err();
        // The bail message sits under the version context: check the chain.
        assert!(format!("{error:#}").contains("already exists"));

        // Both originals survive; the version transaction rolled back to v1
        // with no manifest row, no rewritten note and no consumed queue.
        assert_eq!(std::fs::read(&old).unwrap(), b"png-bytes");
        assert_eq!(std::fs::read(&target).unwrap(), b"different");
        assert_eq!(user_version_of(&conn), 1);
        assert!(manifest_row(&conn, 1, &format!("attachments/{u1}/photo.png")).is_none());
        assert_eq!(
            one::<String>(&conn, "SELECT user_scratchpad FROM meetings WHERE id = 1"),
            original_note
        );
    }

    #[test]
    fn v2_keeps_a_missing_recording_as_a_diagnostic_without_a_manifest_entry() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        seed_v0_history(&conn);
        upgrade(&conn, dir.path(), &[migrate_to_v1], 0).unwrap();

        // The seeded recording points at 'a.wav', which never existed on
        // disk: the reference stays, no manifest row fakes completeness.
        run(&conn, dir.path()).unwrap();

        let recordings: i64 =
            one(&conn, "SELECT COUNT(*) FROM meeting_files WHERE kind = 'recording'");
        assert_eq!(recordings, 0);
        assert_eq!(
            one::<String>(&conn, "SELECT path FROM listen_audio WHERE meeting_id = 2"),
            "a.wav"
        );
        let pending: i64 = one(&conn, "SELECT COUNT(*) FROM pending_file_deletions");
        assert_eq!(pending, 0);
    }

    #[test]
    fn pending_deletions_remove_files_consume_rows_and_skip_unsafe_paths() {
        let dir = TempDir::new().unwrap();
        let conn = open_db(&dir);
        // Fresh latest-version database: run() already processed its empty
        // queue, proving cleanup runs even without a pending migration.
        run(&conn, dir.path()).unwrap();

        let stale = dir.path().join("attachments").join("stale.png");
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, b"x").unwrap();
        conn.execute(
            "INSERT INTO pending_file_deletions (meeting_uuid, revision, relative_path) VALUES
             ('u-stale', 1, 'attachments/stale.png'),
             ('u-gone', 1, 'attachments/never-existed.png'),
             ('u-evil', 1, 'attachments/../listen.db')",
            [],
        )
        .unwrap();

        remove_pending_deletions(&conn, dir.path());

        // The stale file is gone, the never-existing row was consumed as
        // already removed, and only the path-escaping row survives.
        assert!(!stale.exists());
        assert!(dir.path().join("listen.db").exists());
        let remaining: Vec<String> = conn
            .prepare("SELECT relative_path FROM pending_file_deletions")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(remaining, vec!["attachments/../listen.db".to_string()]);
    }

    #[test]
    fn v2_survives_a_copy_failure_and_retries_cleanly() {
        let dir = TempDir::new().unwrap();
        let conn = seed_v1_with_files(&dir);
        let u1 = meeting_uuid(&conn, 1);
        let old = dir.path().join("attachments").join("1").join("photo.png");

        // Simulate a failing disk during the staging copy: the staging name
        // is occupied by a directory, so `fs::copy` onto it errors out.
        let staging_dir = dir
            .path()
            .join("attachments")
            .join(&u1)
            .join("photo.png.migrate-tmp");
        std::fs::create_dir_all(&staging_dir).unwrap();

        let error = run(&conn, dir.path()).unwrap_err();
        assert!(format!("{error:#}").contains("stage"), "{error:#}");

        // The source is untouched and the failed version rolled back.
        assert_eq!(std::fs::read(&old).unwrap(), b"png-bytes");
        assert_eq!(user_version_of(&conn), 1);
        assert!(manifest_row(&conn, 1, &format!("attachments/{u1}/photo.png")).is_none());

        // A relaunch without the fault completes the migration; the copy
        // already published from the earlier attempt is reused, not
        // recopied or duplicated.
        std::fs::remove_dir(&staging_dir).unwrap();
        run(&conn, dir.path()).unwrap();
        assert_eq!(user_version_of(&conn), LATEST_VERSION);
        let moved = dir.path().join("attachments").join(&u1).join("photo.png");
        assert_eq!(std::fs::read(&moved).unwrap(), b"png-bytes");
        assert!(!old.exists());
        let pending: i64 = one(&conn, "SELECT COUNT(*) FROM pending_file_deletions");
        assert_eq!(pending, 0);
    }

    #[test]
    fn a_crash_before_the_post_commit_cleanup_heals_on_next_startup() {
        let dir = TempDir::new().unwrap();
        let conn = seed_v1_with_files(&dir);
        let u1 = meeting_uuid(&conn, 1);
        let u2 = meeting_uuid(&conn, 2);

        // Simulate a crash between the version commit and the cleanup:
        // upgrade() commits the migration but never touches the queue.
        upgrade(&conn, dir.path(), MIGRATIONS, 1).unwrap();
        assert_eq!(user_version_of(&conn), LATEST_VERSION);
        let queued: i64 = one(&conn, "SELECT COUNT(*) FROM pending_file_deletions");
        assert_eq!(queued, 2);
        let old_picture = dir.path().join("attachments").join("1").join("photo.png");
        let old_recording = dir.path().join("listen_audio").join("legacy.flac");
        assert!(old_picture.exists());
        assert!(old_recording.exists());

        // Next startup: the queue is processed even at the latest version.
        run(&conn, dir.path()).unwrap();

        assert!(!old_picture.exists());
        assert!(!old_recording.exists());
        let pending: i64 = one(&conn, "SELECT COUNT(*) FROM pending_file_deletions");
        assert_eq!(pending, 0);
        // The moved copies are intact and referenced by the manifest.
        let moved_picture = dir.path().join("attachments").join(&u1).join("photo.png");
        let moved_recording = dir
            .path()
            .join("listen_audio")
            .join(format!("meeting-{u2}.flac"));
        assert_eq!(std::fs::read(&moved_picture).unwrap(), b"png-bytes");
        assert_eq!(std::fs::read(&moved_recording).unwrap(), b"flac-bytes");
        assert!(manifest_row(&conn, 1, &format!("attachments/{u1}/photo.png")).is_some());
        assert!(manifest_row(&conn, 2, &format!("listen_audio/meeting-{u2}.flac")).is_some());
    }

    // ---- Task 5.1: full recovery drill ----

    /// Recursively copy a directory tree (the backup step of the drill).
    fn copy_dir(src: &Path, dst: &Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let target = dst.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    /// The world every drill step must land in: history intact, playback and
    /// pictures living under uuid paths with a manifest row, tasks preserved.
    /// `recording_migrated` is false for the restored copy: its legacy
    /// absolute path points into the original install, whose file the first
    /// upgrade consumed, so the missing-file branch keeps the reference and
    /// invents no manifest row.
    fn verify_migrated_world(
        conn: &Connection,
        dir: &Path,
        u1: &str,
        u2: &str,
        recording_migrated: bool,
    ) {
        // History: all three meetings survive with their titles.
        assert_eq!(one::<i64>(conn, "SELECT COUNT(*) FROM meetings"), 3);
        assert_eq!(
            one::<String>(conn, "SELECT title FROM meetings WHERE id = 1"),
            "Transcribed"
        );

        // Playback: the recording either moved to its uuid home (in-place
        // upgrade) or kept its legacy reference because the file was gone
        // when this copy was upgraded (missing-file branch: never invent a
        // digest). A legacy absolute path keeps its absolute form; only the
        // file name is rewritten to the uuid one.
        let audio_path: String = one(conn, "SELECT path FROM listen_audio WHERE meeting_id = 2");
        if recording_migrated {
            assert_eq!(
                Path::new(&audio_path)
                    .file_name()
                    .and_then(|name| name.to_str()),
                Some(format!("meeting-{u2}.flac").as_str())
            );
            assert_eq!(std::fs::read(&audio_path).unwrap(), b"flac-bytes");
            assert!(manifest_row(conn, 2, &format!("listen_audio/meeting-{u2}.flac")).is_some());
        } else {
            assert_eq!(
                Path::new(&audio_path)
                    .file_name()
                    .and_then(|name| name.to_str()),
                Some("legacy.flac")
            );
            assert!(!Path::new(&audio_path).exists());
            assert!(manifest_row(conn, 2, &format!("listen_audio/meeting-{u2}.flac")).is_none());
        }

        // Pictures: the attachment moved, the note points at the new home
        // and the manifest carries the published copy.
        assert_eq!(
            std::fs::read(dir.join("attachments").join(u1).join("photo.png")).unwrap(),
            b"png-bytes"
        );
        assert!(!dir.join("attachments").join("1").join("photo.png").exists());
        assert!(manifest_row(conn, 1, &format!("attachments/{u1}/photo.png")).is_some());
        let note: String = one(conn, "SELECT user_scratchpad FROM meetings WHERE id = 1");
        assert!(note.contains(&format!("attachments/{u1}/photo.png")));
        assert!(!note.contains("attachments/1/photo.png"));

        // Tasks survive the move.
        assert_eq!(one::<i64>(conn, "SELECT COUNT(*) FROM tasks"), 1);
        assert_eq!(one::<String>(conn, "SELECT text FROM tasks WHERE id = 1"), "Do it");
    }

    #[test]
    fn a_full_recovery_drill_covers_backup_upgrade_and_a_second_startup() {
        let dir = TempDir::new().unwrap();

        // Old install at v1 with real files, as the previous version left it.
        let old = seed_v1_with_files(&dir);
        let u1 = meeting_uuid(&old, 1);
        let u2 = meeting_uuid(&old, 2);
        // "Stop the old app": nothing holds the database open from here on.
        drop(old);

        // Backup: copy the whole data directory while everything is closed.
        let backup = TempDir::new().unwrap();
        copy_dir(dir.path(), backup.path());

        // First start of the new version: the upgrade runs in place.
        let conn = open_db(&dir);
        run(&conn, dir.path()).unwrap();
        assert_eq!(user_version_of(&conn), LATEST_VERSION);
        verify_migrated_world(&conn, dir.path(), &u1, &u2, true);

        // Second start: the migrated world is idempotent, nothing rewrites.
        drop(conn);
        let conn = open_db(&dir);
        run(&conn, dir.path()).unwrap();
        verify_migrated_world(&conn, dir.path(), &u1, &u2, true);
        drop(conn);

        // Recovery drill: restore the backup into a fresh directory and
        // migrate the copy. The recording file only lived in the original
        // install and its legacy path died with the first upgrade, so the
        // copy exercises the missing-file branch for the recording while
        // everything else lands in the same world.
        let restored = TempDir::new().unwrap();
        copy_dir(backup.path(), restored.path());
        let conn = open_db(&restored);
        run(&conn, restored.path()).unwrap();
        assert_eq!(user_version_of(&conn), LATEST_VERSION);
        verify_migrated_world(&conn, restored.path(), &u1, &u2, false);
    }
}
