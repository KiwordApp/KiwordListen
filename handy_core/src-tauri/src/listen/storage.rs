// Local SQLite persistence for Listen (FR-10, design §3.2).
//
// Owns `listen.db` inside the app data directory: WAL journaling plus a
// busy timeout for concurrent read access from the MCP server (P5), the
// four-table schema, and triggers that keep the FTS5 index in sync with
// the `segments` table. Meeting deletion cascades through the foreign
// key; speaker deletion falls back to the Unknown Speaker row that is
// ensured at startup (P4).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use log::warn;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::AppHandle;

mod clusters;
mod naming;
pub use clusters::MeetingSpeaker;
pub(crate) use clusters::{retro_bind, Cluster};
pub(crate) use naming::{MicSpanRow, RosterRow};
pub use naming::SpeakerCandidate;

/// Fallback speaker row ensured at startup (P4).
pub const UNKNOWN_SPEAKER: &str = "Unknown Speaker";

/// How many co-attendees the People page detail shows (D5).
const PERSON_COOCCURRENCE_LIMIT: usize = 10;

/// The one schema `listen.db` is built from (D2/D10). Development builds do
/// not migrate: fresh and existing databases take the same path here, there
/// is no `user_version` and no upgrade script. Every object is created with
/// `IF NOT EXISTS` so opening an existing database is a no-op.
const BASELINE_SCHEMA_SQL: &str = r#"
-- folders (projects) only; the person/company entity types are legacy.
CREATE TABLE IF NOT EXISTS entities (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type TEXT NOT NULL CHECK (entity_type IN ('folder', 'person', 'company')),
    name TEXT NOT NULL,
    metadata TEXT,
    UNIQUE (entity_type, name)
);

CREATE TABLE IF NOT EXISTS meetings (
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

-- people: one row per real person. `kind` tells a real person from a shared
-- account (a meeting-room device or a dial-in line whose mic is open behind
-- several people); `is_self` marks the local user, at most one row.
CREATE TABLE IF NOT EXISTS people (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'shared')),
    is_self INTEGER NOT NULL DEFAULT 0 CHECK (is_self IN (0, 1))
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_people_self ON people(is_self) WHERE is_self = 1;

-- voice_profiles: one voiceprint per person and embedding model, learned from
-- the clusters they were named on. Keyed by person and model (not by capture
-- side) so a mic-side enrollment matches a loopback cluster; `centroid` is the
-- unit-normalized f32 little-endian vector, `sample_count` weights the running
-- mean and caps at 50. Shared accounts (`kind = 'shared'`) have no single voice
-- and are never enrolled. On-device only, never audio.
CREATE TABLE IF NOT EXISTS voice_profiles (
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    sample_count INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (person_id, model_id)
);

CREATE TABLE IF NOT EXISTS segments (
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
CREATE INDEX IF NOT EXISTS idx_segments_cluster ON segments(meeting_id, cluster_key);
CREATE INDEX IF NOT EXISTS idx_segments_speaker ON segments(speaker_id);

CREATE VIRTUAL TABLE IF NOT EXISTS segments_fts USING fts5(
    text, content='segments', content_rowid='id'
);
CREATE TRIGGER IF NOT EXISTS segments_fts_insert AFTER INSERT ON segments BEGIN
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS segments_fts_delete AFTER DELETE ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text)
    VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER IF NOT EXISTS segments_fts_update AFTER UPDATE OF text ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text)
    VALUES ('delete', old.id, old.text);
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;

-- meeting_speakers: in-meeting voice clusters (a "speaker" role, not a person).
CREATE TABLE IF NOT EXISTS meeting_speakers (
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
CREATE INDEX IF NOT EXISTS idx_meeting_speakers_person ON meeting_speakers(speaker_id);

-- meeting_speaker_centroids: the persisted voiceprint of each in-meeting cluster,
-- written once at stop for every cluster that has a centroid. A separate table
-- (rather than columns on meeting_speakers) keeps the "one baseline, IF NOT
-- EXISTS, no migration" convention: an existing listen.db picks it up untouched.
CREATE TABLE IF NOT EXISTS meeting_speaker_centroids (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    cluster_key TEXT NOT NULL,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    PRIMARY KEY (meeting_id, cluster_key)
);
CREATE INDEX IF NOT EXISTS idx_meeting_speaker_centroids_model
    ON meeting_speaker_centroids(model_id);

CREATE VIEW IF NOT EXISTS resolved_listen_segments AS
SELECT s.id, s.meeting_id, s.start_ms, s.end_ms, s.text, s.chapter_title, s.is_overlapping,
       CASE WHEN c.cluster_key IS NULL THEN u.name
            ELSE COALESCE(p.name, 'Speaker ' || c.display_index) END AS speaker_name,
       CASE WHEN c.cluster_key IS NULL THEN s.speaker_label END AS legacy_label
FROM segments s
LEFT JOIN meeting_speakers c ON c.meeting_id = s.meeting_id AND c.cluster_key = s.cluster_key
LEFT JOIN people p ON p.id = c.speaker_id
LEFT JOIN people u ON u.id = s.speaker_id;

-- meeting_mic_spans: who had an open microphone and when, so the naming
-- candidates of a finished meeting can be recomputed from the database alone.
CREATE TABLE IF NOT EXISTS meeting_mic_spans (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    start_ms INTEGER NOT NULL,
    end_ms INTEGER NOT NULL,
    is_self INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_meeting_mic_spans_meeting ON meeting_mic_spans(meeting_id);

-- person_identifiers: name variants and strong identifiers (email, phone,
-- wechat, google contact). One value maps to one person globally, so the same
-- email can never sit on two people.
CREATE TABLE IF NOT EXISTS person_identifiers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('name', 'email', 'phone', 'wechat', 'google_contact')),
    value TEXT NOT NULL COLLATE NOCASE,
    source TEXT NOT NULL CHECK (source IN ('manual', 'uia', 'google', 'calendar')),
    first_seen INTEGER NOT NULL,
    UNIQUE (kind, value),
    CHECK (kind <> 'email' OR (instr(value, '@') > 1 AND instr(value, '@') < length(value)))
);
CREATE INDEX IF NOT EXISTS idx_person_identifiers_person ON person_identifiers(person_id);

-- Companies come from email domains; the seed lists domains that are not
-- companies, so the app and the MCP server share one rule.
CREATE TABLE IF NOT EXISTS public_mail_domains (domain TEXT PRIMARY KEY);
INSERT OR IGNORE INTO public_mail_domains (domain) VALUES
    ('gmail.com'), ('googlemail.com'), ('outlook.com'), ('hotmail.com'), ('live.com'), ('msn.com'),
    ('yahoo.com'), ('icloud.com'), ('me.com'), ('proton.me'), ('protonmail.com'), ('qq.com'),
    ('foxmail.com'), ('163.com'), ('126.com'), ('yeah.net'), ('sina.com'), ('sohu.com'),
    ('139.com'), ('aliyun.com');
CREATE VIEW IF NOT EXISTS person_companies AS
SELECT i.person_id, lower(substr(i.value, instr(i.value, '@') + 1)) AS domain
FROM person_identifiers i
WHERE i.kind = 'email'
  AND lower(substr(i.value, instr(i.value, '@') + 1)) NOT IN (SELECT domain FROM public_mail_domains);

-- meeting_participants: everyone in the meeting, including silently present
-- attendees who never had a mic open.
CREATE TABLE IF NOT EXISTS meeting_participants (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    role TEXT CHECK (role IN ('organizer', 'attendee')),
    spoke INTEGER NOT NULL DEFAULT 0 CHECK (spoke IN (0, 1)),
    source TEXT NOT NULL CHECK (source IN ('roster', 'voice', 'calendar', 'manual')),
    first_seen_ms INTEGER,
    last_seen_ms INTEGER,
    PRIMARY KEY (meeting_id, person_id)
);
CREATE INDEX IF NOT EXISTS idx_meeting_participants_person ON meeting_participants(person_id);

-- tasks: action items, one assignee per row; replaces the old meetings.action_items
-- JSON column (D6). A row points either at a person (assignee_id / requester_id) or
-- at a voice cluster of this meeting (assignee_cluster_key / requester_cluster_key),
-- keeping the raw assignee text as a last-resort label.
CREATE TABLE IF NOT EXISTS tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    item_key TEXT NOT NULL,
    text TEXT NOT NULL,
    assignee_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    assignee_cluster_key TEXT,
    assignee_text TEXT,
    requester_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
    requester_cluster_key TEXT,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'done')),
    due_at INTEGER,
    position INTEGER NOT NULL,
    UNIQUE (meeting_id, item_key)
);
CREATE INDEX IF NOT EXISTS idx_tasks_assignee ON tasks(assignee_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_requester ON tasks(requester_id, status);

-- resolved_tasks: read every task with its display names resolved. The assignee
-- follows the cluster it points at, redirecting through `merged_into`, so a task
-- keeps up when the speaker is later named or merged without any rewrite.
CREATE VIEW IF NOT EXISTS resolved_tasks AS
SELECT t.id, t.meeting_id, t.text, t.status, t.due_at, t.position, t.assignee_text,
       COALESCE(t.assignee_id, ac.speaker_id) AS assignee_person_id,
       COALESCE(ap.name, acp.name, 'Speaker ' || ac.display_index, t.assignee_text) AS assignee_name,
       COALESCE(t.requester_id, rc.speaker_id) AS requester_person_id,
       COALESCE(rp.name, rcp.name, 'Speaker ' || rc.display_index) AS requester_name
FROM tasks t
LEFT JOIN people ap ON ap.id = t.assignee_id
LEFT JOIN meeting_speakers ao ON ao.meeting_id = t.meeting_id AND ao.cluster_key = t.assignee_cluster_key
LEFT JOIN meeting_speakers ac ON ac.meeting_id = ao.meeting_id AND ac.cluster_key = COALESCE(ao.merged_into, ao.cluster_key)
LEFT JOIN people acp ON acp.id = ac.speaker_id
LEFT JOIN people rp ON rp.id = t.requester_id
LEFT JOIN meeting_speakers ro ON ro.meeting_id = t.meeting_id AND ro.cluster_key = t.requester_cluster_key
LEFT JOIN meeting_speakers rc ON rc.meeting_id = ro.meeting_id AND rc.cluster_key = COALESCE(ro.merged_into, ro.cluster_key)
LEFT JOIN people rcp ON rcp.id = rc.speaker_id;

-- listen_audio: the recorded audio of one meeting, at most one row per meeting
-- (D4). Deleting the meeting cascades to this row; the audio file on disk is
-- removed by the storage layer, which owns the recording directory.
CREATE TABLE IF NOT EXISTS listen_audio (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    codec TEXT NOT NULL,
    sample_rate INTEGER NOT NULL,
    channels INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

-- segment_highlights: user-marked key lines (D7). One row per marked segment;
-- deleting the segment or its meeting clears the mark.
CREATE TABLE IF NOT EXISTS segment_highlights (
    segment_id INTEGER PRIMARY KEY REFERENCES segments(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);
"#;

/// One segment to persist with a finished session; speaker attribution is
/// resolved by the Duration Winner rule (FR-5) before persisting. The
/// legacy `speaker_label` column is always written NULL (joint labels were
/// retired: the UIA roster only knows mic state, not actual speech), but
/// stays in the schema and in `StoredSegment` for rows saved by older
/// builds.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SegmentInput {
    pub speaker_id: Option<i64>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub chapter_title: Option<String>,
    pub is_overlapping: bool,
}

/// List/search row for the History module (FR-11): one finished session.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct MeetingSummary {
    pub id: i64,
    pub mode: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub segment_count: i64,
}

/// One stored segment as rendered in the detail view: display name resolved
/// through the speakers table. `speaker_label` only carries historical
/// joint labels from older builds; new rows always leave it NULL.
/// `cluster_key` is the voice cluster the segment was attributed to, so a UI
/// can offer naming that speaker right where the line is read; NULL for rows
/// captured before clustering or with no attribution.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct StoredSegment {
    pub id: i64,
    pub speaker_name: Option<String>,
    pub speaker_label: Option<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
    pub chapter_title: Option<String>,
    pub is_overlapping: bool,
    pub cluster_key: Option<String>,
    /// Whether the user marked this line as a highlight (D7); read with the
    /// segments so the detail view can show and filter marks.
    pub highlighted: bool,
}

/// One meeting's saved recording (D4): the FLAC file on disk plus the metadata
/// the detail view needs to reach it and to render its position and duration.
/// `path` is the absolute file path handed to the asset protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct AudioRecording {
    pub meeting_id: i64,
    pub path: String,
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub duration_ms: i64,
    pub bytes: i64,
    pub created_at: i64,
}

/// One structured section of the AI-generated enhanced summary, written
/// back through the MCP server (Granola `enhanced_summary` chapters).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct SummarySection {
    pub title: String,
    pub content: String,
}

/// Completion state of one action item (the `tasks.status` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ActionItemStatus {
    Open,
    Done,
}

/// One action item derived by the AI agent from a meeting, read from the
/// `tasks` table through `resolved_tasks` (D6). The `assignee` is the
/// resolved display name, so it follows a speaker as they are named or
/// merged. The `id` is the row identity the app edits against (check,
/// retext, assign) without touching the AI-owned `item_key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ActionItem {
    pub id: i64,
    pub task: String,
    pub assignee: Option<String>,
    pub status: ActionItemStatus,
}

/// Detail payload for one meeting: metadata plus its segments on the
/// capture timeline (P1), sorted by `start_ms` so both tracks interleave
/// in speaking order. The user scratchpad and the AI-written summary come
/// from the Granola columns (null when absent); the action items come from
/// the `tasks` table through `resolved_tasks` (null when the meeting has
/// none).
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct MeetingDetail {
    pub id: i64,
    pub mode: String,
    pub title: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub user_scratchpad: Option<String>,
    pub enhanced_summary: Option<Vec<SummarySection>>,
    pub action_items: Option<Vec<ActionItem>>,
    pub calendar_event_id: Option<String>,
    pub folder_id: Option<i64>,
    /// The meeting's saved recording, `None` when it has none or its file is
    /// gone; the detail view hides playback in both cases (FR: graceful).
    pub audio: Option<AudioRecording>,
    pub segments: Vec<StoredSegment>,
}

/// One row of the people directory: the id, the current display name, the two
/// account markers the Speakers page toggles (`kind`, `is_self`) and the emails
/// the user typed by hand (D4).
#[derive(Debug, Clone, PartialEq)]
pub struct PersonSummary {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub is_self: bool,
    pub emails: Vec<String>,
}

/// Someone who shares meetings with a person (D5), with how many meetings and
/// when they last met. Shared accounts and the local user are never listed.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct PersonCooccurrence {
    pub person_id: i64,
    pub name: String,
    pub meetings: i64,
    pub last_met: i64,
}

/// One open task in a debt-direction query (D6): the text, the meeting it came
/// from, and the resolved assignee / requester display names.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct TaskDebt {
    pub id: i64,
    pub meeting_id: i64,
    pub text: String,
    pub assignee: Option<String>,
    pub requester: Option<String>,
    pub due_at: Option<i64>,
}

/// One row of the People page list (D5/D6): the directory fields plus the
/// derived company, participation and open-task counts the page shows at a
/// glance, loaded in one pass so the list never runs a query per row.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct PersonOverview {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub is_self: bool,
    pub emails: Vec<String>,
    pub companies: Vec<String>,
    pub meeting_count: i64,
    pub open_task_count: i64,
}

/// One identifier of a person shown on the People page detail (D4). Only `name`
/// and `email` are exposed; phone, wechat and voice data never reach the UI.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct PersonIdentifier {
    pub kind: String,
    pub value: String,
}

/// Everything the People page detail shows for one person (D5/D6): identifiers,
/// companies, the meetings they joined (including ones they stayed silent in),
/// their open action items in either direction and the people they meet most.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct PersonDetail {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub is_self: bool,
    pub identifiers: Vec<PersonIdentifier>,
    pub companies: Vec<String>,
    pub meetings: Vec<MeetingSummary>,
    pub tasks: Vec<TaskDebt>,
    pub cooccurrences: Vec<PersonCooccurrence>,
}

/// What a merge would fold in, shown before the user confirms (D4): the
/// meetings that will also list the survivor and how many identifiers move.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct MergePreview {
    pub from_name: String,
    pub into_name: String,
    pub meetings: i64,
    pub identifiers: i64,
}

pub struct StorageManager {
    conn: Mutex<Connection>,
    /// Directory of the recorded audio files (D4): next to `listen.db`, so a
    /// test's tempdir keeps both together. The storage layer owns it because
    /// it also removes the files when a recording is deleted or pruned.
    audio_dir: PathBuf,
    #[allow(dead_code)] // consumed by the speaker resolver (task 5.x)
    unknown_speaker_id: i64,
}

impl StorageManager {
    /// Open (or create) `listen.db` inside the app data directory (FR-10).
    pub fn new(app: &AppHandle) -> Result<Self> {
        let dir = crate::portable::app_data_dir(app).context("resolve app data dir")?;
        std::fs::create_dir_all(&dir).context("create app data dir")?;
        Self::open_at(&dir.join("listen.db"))
    }

    /// Open (or create) the database at an explicit path; tests use this
    /// against a tempdir.
    pub fn open_at(db_path: &Path) -> Result<Self> {
        let conn = Connection::open(db_path)
            .with_context(|| format!("open listen db at {}", db_path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // Concurrent readers (MCP server) must not fail mid-write (P5).
        conn.busy_timeout(Duration::from_millis(5000))?;
        // SQLite defaults foreign keys to off; cascades rely on them.
        // Must be set before the schema so FK clauses apply (FR-1).
        conn.pragma_update(None, "foreign_keys", true)?;
        // One baseline schema for every database (D2/D10): a fresh file and an
        // existing one take the same path and there is no versioned migration.
        conn.execute_batch(BASELINE_SCHEMA_SQL).context("initialize listen db")?;
        let unknown_speaker_id = ensure_unknown_speaker(&conn)?;
        let audio_dir = db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("listen_audio");
        Ok(Self {
            conn: Mutex::new(conn),
            audio_dir,
            unknown_speaker_id,
        })
    }

    /// Directory the session recorder writes a meeting's audio into.
    pub fn audio_dir(&self) -> &Path {
        &self.audio_dir
    }

    /// Id of the Unknown Speaker row (P4); segments re-point here when
    /// their speaker is deleted.
    pub fn unknown_speaker_id(&self) -> i64 {
        self.unknown_speaker_id
    }

    /// Get or create a local speaker row by display name and return its id.
    /// Used at session teardown to map UIA speaker names (trusted verbatim,
    /// FR-4) onto the speakers table.
    pub fn ensure_speaker(&self, name: &str) -> Result<i64> {
        let conn = self.lock_conn();
        // A UIA name that now belongs to a renamed or merged person finds them again.
        if let Some(id) = naming::person_by_name_or_alias(&conn, name)? {
            return Ok(id);
        }
        conn.execute(
            "INSERT INTO people (name) VALUES (?1) ON CONFLICT(name) DO NOTHING",
            [name],
        )?;
        conn.query_row("SELECT id FROM people WHERE name = ?1", [name], |row| {
            row.get(0)
        })
        .context("fetch speaker id")
    }

    /// Persist a finished session atomically: the meeting row plus every
    /// segment; the FTS index fills itself via the insert trigger (NFR-4).
    pub fn save_meeting(
        &self,
        mode: &str,
        title: &str,
        started_at: i64,
        ended_at: i64,
        segments: &[SegmentInput],
    ) -> Result<i64> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO meetings (mode, title, started_at, ended_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![mode, title, started_at, ended_at],
        )?;
        let meeting_id = tx.last_insert_rowid();
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments
                    (meeting_id, speaker_id, speaker_label, start_ms, end_ms, text,
                     chapter_title, is_overlapping)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for segment in segments {
                stmt.execute(rusqlite::params![
                    meeting_id,
                    segment.speaker_id,
                    None::<String>, // legacy speaker_label column
                    segment.start_ms,
                    segment.end_ms,
                    segment.text,
                    segment.chapter_title,
                    segment.is_overlapping,
                ])?;
            }
        }
        tx.commit()?;
        Ok(meeting_id)
    }

    /// Insert the active row of a session that just started successfully:
    /// `ended_at` stays NULL until `complete_meeting` finishes it, so the
    /// MCP server can find the meeting in progress (FR-1, task 1.1).
    pub fn create_active_meeting(&self, mode: &str, title: &str, started_at: i64) -> Result<i64> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO meetings (mode, title, started_at, ended_at) VALUES (?1, ?2, ?3, NULL)",
            rusqlite::params![mode, title, started_at],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Append one finalized segment to an active meeting (task 1.1) and
    /// return its row id (used by the live collector to merge same-speaker
    /// continuations into this row later). The mapping that produced the
    /// `SegmentInput` is shared with stop-time retries (session.rs) so
    /// incremental and final writes cannot diverge.
    pub fn append_meeting_segment(&self, meeting_id: i64, segment: &SegmentInput) -> Result<i64> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO segments
                (meeting_id, speaker_id, speaker_label, start_ms, end_ms, text,
                 chapter_title, is_overlapping)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                meeting_id,
                segment.speaker_id,
                None::<String>, // legacy speaker_label column
                segment.start_ms,
                segment.end_ms,
                segment.text,
                segment.chapter_title,
                segment.is_overlapping,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Merge a same-speaker continuation into an existing row: the row takes
    /// the caller's already-joined `merged_text` (the caller owns the
    /// script-aware separator) and its `end_ms` is extended to the
    /// continuation's end. The FTS index follows through the
    /// `segments_fts_update` trigger (NFR-4).
    pub fn merge_meeting_segment(&self, row_id: i64, merged_text: &str, end_ms: i64) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE segments SET text = ?2, end_ms = ?3 WHERE id = ?1",
            rusqlite::params![row_id, merged_text, end_ms],
        )?;
        anyhow::ensure!(updated == 1, "segment {row_id} not found");
        Ok(())
    }

    /// Mark a meeting finished once every accepted segment is persisted
    /// (task 1.1). The row must exist; completing an unknown id is an error
    /// instead of a silent no-op.
    pub fn complete_meeting(&self, meeting_id: i64, ended_at: i64) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET ended_at = ?1 WHERE id = ?2",
            rusqlite::params![ended_at, meeting_id],
        )?;
        anyhow::ensure!(updated == 1, "meeting {meeting_id} not found");
        Ok(())
    }

    /// Rename one meeting (task 2.1). The caller owns normalization; the row
    /// must exist, so renaming an unknown id is an error instead of a silent
    /// no-op (matching `complete_meeting`).
    pub fn set_meeting_title(&self, meeting_id: i64, title: &str) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET title = ?2 WHERE id = ?1",
            rusqlite::params![meeting_id, title],
        )?;
        anyhow::ensure!(updated == 1, "meeting {meeting_id} not found");
        Ok(())
    }

    /// All finished sessions, newest first (FR-11 list view).
    pub fn list_meetings(&self) -> Result<Vec<MeetingSummary>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                    (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id)
             FROM meetings m
             ORDER BY m.started_at DESC",
        )?;
        let meetings = stmt
            .query_map([], row_to_summary)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(meetings)
    }

    /// One meeting with its segments interleaved on the capture timeline
    /// (P1), or `None` when the id is unknown. Granola columns are parsed
    /// from JSON; corrupted payloads degrade to `None` with a warning so
    /// the detail view keeps working (FR-4).
    pub fn get_meeting(&self, id: i64) -> Result<Option<MeetingDetail>> {
        let conn = self.lock_conn();
        let (mode, title, started_at, ended_at, user_scratchpad, enhanced_summary, calendar_event_id, folder_id) = match conn.query_row(
            "SELECT mode, title, started_at, ended_at, user_scratchpad, enhanced_summary,
                    calendar_event_id, folder_id
             FROM meetings WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<i64>>(7)?,
                ))
            },
        ) {
            Ok(row) => row,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut stmt = conn.prepare(
            "SELECT seg.id, seg.speaker_name, seg.legacy_label, seg.start_ms, seg.end_ms,
                    seg.text, seg.chapter_title, seg.is_overlapping, raw.cluster_key,
                    (h.segment_id IS NOT NULL) AS highlighted
             FROM resolved_listen_segments seg
             JOIN segments raw ON raw.id = seg.id
             LEFT JOIN segment_highlights h ON h.segment_id = seg.id
             WHERE seg.meeting_id = ?1
             ORDER BY seg.start_ms ASC",
        )?;
        let segments = stmt
            .query_map([id], |row| {
                Ok(StoredSegment {
                    id: row.get(0)?,
                    speaker_name: row.get(1)?,
                    speaker_label: row.get(2)?,
                    start_ms: row.get(3)?,
                    end_ms: row.get(4)?,
                    text: row.get(5)?,
                    chapter_title: row.get(6)?,
                    is_overlapping: row.get(7)?,
                    cluster_key: row.get(8)?,
                    highlighted: row.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some(MeetingDetail {
            id,
            mode,
            title,
            started_at,
            ended_at,
            user_scratchpad,
            enhanced_summary: parse_json_column(&enhanced_summary, "enhanced_summary", id),
            action_items: load_action_items(&conn, id)?,
            calendar_event_id,
            folder_id,
            audio: load_audio(&conn, id)?,
            segments,
        }))
    }

    /// A page of stored segments strictly older than `before_start_ms`,
    /// oldest first. The SQL walks newest-first so `LIMIT` keeps the rows
    /// nearest the cursor, then the page is reversed into display order.
    /// Powers the status overlay's scroll-back history (FR-5).
    pub fn meeting_segments_before(
        &self,
        id: i64,
        before_start_ms: i64,
        limit: u32,
    ) -> Result<Vec<StoredSegment>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT seg.id, seg.speaker_name, seg.legacy_label, seg.start_ms, seg.end_ms,
                    seg.text, seg.chapter_title, seg.is_overlapping, raw.cluster_key,
                    (h.segment_id IS NOT NULL) AS highlighted
             FROM resolved_listen_segments seg
             JOIN segments raw ON raw.id = seg.id
             LEFT JOIN segment_highlights h ON h.segment_id = seg.id
             WHERE seg.meeting_id = ?1 AND seg.start_ms < ?2
             ORDER BY seg.start_ms DESC
             LIMIT ?3",
        )?;
        let mut segments = stmt
            .query_map(rusqlite::params![id, before_start_ms, limit], |row| {
                Ok(StoredSegment {
                    id: row.get(0)?,
                    speaker_name: row.get(1)?,
                    speaker_label: row.get(2)?,
                    start_ms: row.get(3)?,
                    end_ms: row.get(4)?,
                    text: row.get(5)?,
                    chapter_title: row.get(6)?,
                    is_overlapping: row.get(7)?,
                    cluster_key: row.get(8)?,
                    highlighted: row.get(9)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        segments.reverse();
        Ok(segments)
    }

    /// Set or clear the user scratchpad of a meeting (FR-5): the highest-
    /// weight semantic anchor typed live during the session. `None` clears
    /// it. Unknown meeting ids are an explicit error, never a silent no-op.
    pub fn set_meeting_scratchpad(&self, meeting_id: i64, scratchpad: Option<String>) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET user_scratchpad = ?1 WHERE id = ?2",
            rusqlite::params![scratchpad, meeting_id],
        )?;
        anyhow::ensure!(updated == 1, "meeting {meeting_id} not found");
        Ok(())
    }

    /// Compare-and-swap write of the AI-enhanced summary (FR-3): the
    /// summary is co-edited by MCP agents and the app, so a write only
    /// lands when the stored value still equals `base` — the sections the
    /// editor was loaded from or last saved. The read-compare-write runs
    /// inside one immediate transaction so concurrent writers serialize.
    /// Stored NULL or empty compares as `[]`; corrupted stored JSON never
    /// matches, so a stale view can never clobber a payload it cannot
    /// parse. Empty `sections` stores NULL. Unknown meeting ids are an
    /// explicit error. Returns false when nothing was written.
    pub fn set_meeting_summary(
        &self,
        meeting_id: i64,
        base: &[SummarySection],
        sections: &[SummarySection],
    ) -> Result<bool> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let raw: Option<String> = tx
            .query_row(
                "SELECT enhanced_summary FROM meetings WHERE id = ?1",
                [meeting_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("meeting {meeting_id} not found"))?;
        // NULL and empty strings compare as the empty list; corrupted JSON
        // parses to `None`, which never equals any base.
        let stored: Option<Vec<SummarySection>> = match &raw {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).ok(),
            _ => Some(Vec::new()),
        };
        if !stored.as_deref().is_some_and(|stored| stored == base) {
            return Ok(false);
        }
        let value =
            if sections.is_empty() { None } else { Some(serde_json::to_string(sections)?) };
        tx.execute(
            "UPDATE meetings SET enhanced_summary = ?1 WHERE id = ?2",
            rusqlite::params![value, meeting_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Toggle one action item's completion (FR-9/D6). The `tasks` table is
    /// co-owned by MCP agents and the app; the app only flips `status` and
    /// leaves the row identity alone, so a later MCP rewrite still matches it
    /// by `item_key` and keeps the change. Unknown task ids are an explicit
    /// error, never a silent no-op.
    pub fn set_task_status(&self, task_id: i64, done: bool) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE tasks SET status = ?1 WHERE id = ?2",
            rusqlite::params![if done { "done" } else { "open" }, task_id],
        )?;
        anyhow::ensure!(updated == 1, "task {task_id} not found");
        Ok(())
    }

    /// Edit the text of one action item (FR-9). The AI-owned `item_key` stays
    /// put, so the row keeps its MCP identity across the edit. Unknown task ids
    /// are an explicit error.
    pub fn set_task_text(&self, task_id: i64, text: &str) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE tasks SET text = ?1 WHERE id = ?2",
            rusqlite::params![text, task_id],
        )?;
        anyhow::ensure!(updated == 1, "task {task_id} not found");
        Ok(())
    }

    /// Assign (or clear, with `None`) one action item's assignee as a person
    /// (FR-9/D6). A manual pick overrides the AI's voice-cluster guess, so the
    /// cluster key and the raw label are cleared and `resolved_tasks` reads the
    /// person. Unknown task ids are an explicit error.
    pub fn set_task_assignee(&self, task_id: i64, person_id: Option<i64>) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE tasks SET assignee_id = ?1, assignee_cluster_key = NULL, assignee_text = NULL
             WHERE id = ?2",
            rusqlite::params![person_id, task_id],
        )?;
        anyhow::ensure!(updated == 1, "task {task_id} not found");
        Ok(())
    }

    /// Search the transcript and the meeting titles, returned as meeting
    /// summaries (FR-11, task 2.1). Each whitespace-separated term is
    /// double-quoted for FTS5 so user input can never inject its syntax; a
    /// meeting is returned when every term appears in its transcript text
    /// *or* in its title (case-insensitive), so zero-segment meetings stay
    /// findable by name.
    pub fn search_meetings(&self, query: &str) -> Result<Vec<MeetingSummary>> {
        let terms: Vec<&str> = query.split_whitespace().collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }

        let match_expr = terms
            .iter()
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");

        // One literal `%term%` pattern per term, ANDed: the title must hold
        // every term. Indices are explicit so the FTS parameter can follow.
        let title_conditions = (1..=terms.len())
            .map(|i| format!("LOWER(m.title) LIKE ?{i} ESCAPE '\\'"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let match_index = terms.len() + 1;
        let sql = format!(
            "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                    (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id)
             FROM meetings m
             WHERE {title_conditions}
             UNION
             SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                    (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id)
             FROM segments_fts f
             JOIN segments seg ON seg.id = f.rowid
             JOIN meetings m ON m.id = seg.meeting_id
             WHERE segments_fts MATCH ?{match_index}
             GROUP BY m.id
             ORDER BY started_at DESC"
        );

        let patterns: Vec<String> = terms.iter().map(|term| like_pattern(term)).collect();
        let params = patterns.iter().chain(std::iter::once(&match_expr));
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(&sql)?;
        let meetings = stmt
            .query_map(rusqlite::params_from_iter(params), row_to_summary)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(meetings)
    }

    /// Delete a meeting; its segments are removed by the foreign key
    /// cascade and the FTS index by the delete trigger (NFR-4). Its recording
    /// file is removed too: the cascade only drops the metadata row, and the
    /// file is not part of the database (FR-1 of the audio change).
    pub fn delete_meeting(&self, id: i64) -> Result<()> {
        // Read the path before the delete: the cascade takes the row with it.
        let path = {
            let conn = self.lock_conn();
            let path = conn
                .query_row("SELECT path FROM listen_audio WHERE meeting_id = ?1", [id], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?;
            conn.execute("DELETE FROM meetings WHERE id = ?1", [id])?;
            path
        };
        if let Some(path) = path {
            remove_recording_file(&path);
        }
        Ok(())
    }

    /// Store (or replace) a meeting's recording metadata after the recorder
    /// finalized its file. One row per meeting (D4).
    pub fn save_audio(&self, audio: &AudioRecording) -> Result<()> {
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO listen_audio
                (meeting_id, path, codec, sample_rate, channels, duration_ms, bytes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(meeting_id) DO UPDATE SET
                path = excluded.path,
                codec = excluded.codec,
                sample_rate = excluded.sample_rate,
                channels = excluded.channels,
                duration_ms = excluded.duration_ms,
                bytes = excluded.bytes,
                created_at = excluded.created_at",
            rusqlite::params![
                audio.meeting_id,
                audio.path,
                audio.codec,
                audio.sample_rate,
                audio.channels,
                audio.duration_ms,
                audio.bytes,
                audio.created_at,
            ],
        )?;
        Ok(())
    }

    /// A meeting's recording metadata, or `None` when it has none.
    pub fn get_audio(&self, meeting_id: i64) -> Result<Option<AudioRecording>> {
        load_audio(&self.lock_conn(), meeting_id)
    }

    /// Drop a meeting's recording on its own (FR: independent deletion): the
    /// file and its metadata row go, while the meeting, its segments and its
    /// highlights stay untouched. Unknown ids are a no-op.
    pub fn delete_audio(&self, meeting_id: i64) -> Result<()> {
        let path = {
            let conn = self.lock_conn();
            let path = conn
                .query_row(
                    "SELECT path FROM listen_audio WHERE meeting_id = ?1",
                    [meeting_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            conn.execute("DELETE FROM listen_audio WHERE meeting_id = ?1", [meeting_id])?;
            path
        };
        if let Some(path) = path {
            remove_recording_file(&path);
        }
        Ok(())
    }

    /// Retention sweep (D9): remove every recording saved before `cutoff_ms`
    /// and its file, leaving the meeting and its transcript intact. Runs at
    /// startup; returns how many recordings were pruned.
    pub fn prune_audio_before(&self, cutoff_ms: i64) -> Result<usize> {
        let paths = {
            let conn = self.lock_conn();
            let paths = {
                let mut stmt =
                    conn.prepare("SELECT path FROM listen_audio WHERE created_at < ?1")?;
                let rows =
                    stmt.query_map([cutoff_ms], |row| row.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                rows
            };
            conn.execute("DELETE FROM listen_audio WHERE created_at < ?1", [cutoff_ms])?;
            paths
        };
        for path in &paths {
            remove_recording_file(path);
        }
        Ok(paths.len())
    }

    /// Mark or unmark one stored line as a highlight (D7). Marking an already
    /// marked line and unmarking an unmarked one are both no-ops.
    pub fn set_segment_highlight(&self, segment_id: i64, highlighted: bool, now_ms: i64) -> Result<()> {
        let conn = self.lock_conn();
        if highlighted {
            conn.execute(
                "INSERT INTO segment_highlights (segment_id, created_at) VALUES (?1, ?2)
                 ON CONFLICT(segment_id) DO NOTHING",
                rusqlite::params![segment_id, now_ms],
            )?;
        } else {
            conn.execute(
                "DELETE FROM segment_highlights WHERE segment_id = ?1",
                [segment_id],
            )?;
        }
        Ok(())
    }

    /// All people rows (including Unknown Speaker); the directory UI
    /// disables rename/delete for the Unknown row (FR-12).
    pub fn list_speakers(&self) -> Result<Vec<PersonSummary>> {
        let conn = self.lock_conn();
        // Load every email in one query, then attach it to its person, so the
        // directory does not run a query per row.
        let mut emails: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT person_id, value FROM person_identifiers
                 WHERE kind = 'email' ORDER BY value",
            )?;
            for row in stmt
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            {
                let (person, value) = row?;
                emails.entry(person).or_default().push(value);
            }
        }
        let mut stmt = conn.prepare(
            "SELECT id, name, kind, is_self FROM people ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            Ok(PersonSummary {
                id,
                name: row.get(1)?,
                kind: row.get(2)?,
                is_self: row.get(3)?,
                emails: emails.get(&id).cloned().unwrap_or_default(),
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// The People page list (D5/D6): every person with their emails, companies,
    /// participation count and open action-item count, loaded in one pass so the
    /// page never runs a query per row.
    pub fn list_people(&self) -> Result<Vec<PersonOverview>> {
        let conn = self.lock_conn();
        let mut emails: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT person_id, value FROM person_identifiers
                 WHERE kind = 'email' ORDER BY value",
            )?;
            for row in stmt
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            {
                let (person, value) = row?;
                emails.entry(person).or_default().push(value);
            }
        }
        let mut companies: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT person_id, domain FROM person_companies ORDER BY domain",
            )?;
            for row in stmt
                .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            {
                let (person, domain) = row?;
                companies.entry(person).or_default().push(domain);
            }
        }
        let mut stmt = conn.prepare(
            "SELECT p.id, p.name, p.kind, p.is_self,
                    (SELECT count(*) FROM meeting_participants mp WHERE mp.person_id = p.id),
                    (SELECT count(*) FROM resolved_tasks t
                      WHERE t.status = 'open'
                        AND (t.assignee_person_id = p.id OR t.requester_person_id = p.id))
             FROM people p ORDER BY p.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            Ok(PersonOverview {
                id,
                name: row.get(1)?,
                kind: row.get(2)?,
                is_self: row.get(3)?,
                emails: emails.get(&id).cloned().unwrap_or_default(),
                companies: companies.get(&id).cloned().unwrap_or_default(),
                meeting_count: row.get(4)?,
                open_task_count: row.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Everything the People page detail shows for one person (D4/D5/D6): the
    /// identifiers, companies, joined meetings, open action items and the people
    /// they meet most often, all read under one lock.
    pub fn person_detail(&self, person_id: i64) -> Result<PersonDetail> {
        let conn = self.lock_conn();
        let (name, kind, is_self) = conn
            .query_row(
                "SELECT name, kind, is_self FROM people WHERE id = ?1",
                [person_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .with_context(|| format!("person {person_id} not found"))?;
        Ok(PersonDetail {
            id: person_id,
            name,
            kind,
            is_self,
            identifiers: identifiers_of(&conn, person_id)?,
            companies: companies_of(&conn, person_id)?,
            meetings: meetings_of(&conn, person_id)?,
            tasks: tasks_of(&conn, person_id)?,
            cooccurrences: cooccurrences_of(&conn, person_id, PERSON_COOCCURRENCE_LIMIT)?,
        })
    }

    /// What merging `from` into `into` would fold in (D4), so the UI can show the
    /// impact before the user confirms.
    pub fn merge_preview(&self, from: i64, into: i64) -> Result<MergePreview> {
        anyhow::ensure!(from != into, "choose two different people");
        let conn = self.lock_conn();
        let from_name: String = conn
            .query_row("SELECT name FROM people WHERE id = ?1", [from], |r| r.get(0))
            .with_context(|| format!("person {from} not found"))?;
        let into_name: String = conn
            .query_row("SELECT name FROM people WHERE id = ?1", [into], |r| r.get(0))
            .with_context(|| format!("person {into} not found"))?;
        let meetings: i64 = conn.query_row(
            "SELECT count(DISTINCT meeting_id) FROM meeting_participants WHERE person_id = ?1",
            [from],
            |row| row.get(0),
        )?;
        let identifiers: i64 = conn.query_row(
            "SELECT count(*) FROM person_identifiers WHERE person_id = ?1",
            [from],
            |row| row.get(0),
        )?;
        Ok(MergePreview {
            from_name,
            into_name,
            meetings,
            identifiers,
        })
    }

    /// Attach a hand-entered email to a person (D4). Emails are global: one that
    /// already belongs to somebody else comes back as a merge hint (P4), never as
    /// a silent move.
    pub fn add_person_email(&self, person_id: i64, email: &str) -> Result<()> {
        anyhow::ensure!(
            person_id != self.unknown_speaker_id,
            "the Unknown Speaker has no email"
        );
        let conn = self.lock_conn();
        naming::record_email(&conn, person_id, email)?;
        Ok(())
    }

    /// Remove one of a person's emails (D4): only the user can add or delete them.
    pub fn remove_person_email(&self, person_id: i64, email: &str) -> Result<()> {
        let conn = self.lock_conn();
        naming::remove_email(&conn, person_id, email)?;
        Ok(())
    }

    /// Companies this person works at, derived from their email domains (D5);
    /// the `person_companies` view already drops public mail domains.
    pub fn person_companies(&self, person_id: i64) -> Result<Vec<String>> {
        companies_of(&self.lock_conn(), person_id)
    }

    /// People who share meetings with `person` (D5): most meetings first, most
    /// recent as the tiebreak. Shared accounts and the local user are left out,
    /// so the result is the real people they actually sit in meetings with.
    pub fn person_cooccurrences(&self, person_id: i64, limit: usize) -> Result<Vec<PersonCooccurrence>> {
        cooccurrences_of(&self.lock_conn(), person_id, limit)
    }

    /// Open tasks the local user owes others (D6), read from `resolved_tasks`.
    /// Requires someone marked as `is_self`; without that the answer is
    /// undefined, so it is an explicit error rather than an empty list.
    pub fn tasks_i_owe(&self) -> Result<Vec<TaskDebt>> {
        let conn = self.lock_conn();
        ensure_self_marked(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT t.id, t.meeting_id, t.text, t.assignee_name, t.requester_name, t.due_at
             FROM resolved_tasks t
             JOIN people s ON s.id = t.assignee_person_id AND s.is_self = 1
             WHERE t.status = 'open'
             ORDER BY t.meeting_id DESC, t.position ASC, t.id ASC",
        )?;
        let rows = stmt.query_map([], task_debt_row)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Open tasks others owe the local user (D6): requested by the local user
    /// and not assigned back to them, read from `resolved_tasks`.
    pub fn tasks_owed_to_me(&self) -> Result<Vec<TaskDebt>> {
        let conn = self.lock_conn();
        ensure_self_marked(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT t.id, t.meeting_id, t.text, t.assignee_name, t.requester_name, t.due_at
             FROM resolved_tasks t
             JOIN people r ON r.id = t.requester_person_id AND r.is_self = 1
             WHERE t.status = 'open'
               AND (t.assignee_person_id IS NULL
                    OR t.assignee_person_id NOT IN (SELECT id FROM people WHERE is_self = 1))
             ORDER BY t.meeting_id DESC, t.position ASC, t.id ASC",
        )?;
        let rows = stmt.query_map([], task_debt_row)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Rename a speaker; the Unknown Speaker is protected because P4
    /// semantics depend on that row staying stable. A name collision with
    /// another row surfaces as a UNIQUE constraint error to the caller.
    pub fn rename_speaker(&self, id: i64, name: &str) -> Result<()> {
        anyhow::ensure!(
            id != self.unknown_speaker_id,
            "cannot rename the Unknown Speaker"
        );
        self.transaction(|tx| {
            anyhow::ensure!(!name.trim().is_empty(), "choose a person's name");
            if let Some(other) = tx.query_row("SELECT id FROM people WHERE name=?1 AND id<>?2",
                rusqlite::params![name, id], |r| r.get::<_, i64>(0)).optional()? {
                anyhow::bail!("name already belongs to speaker {other}; merge the two people instead");
            }
            if let Some(other) = tx.query_row("SELECT person_id FROM person_identifiers WHERE kind='name' AND value=?1 AND person_id<>?2",
                rusqlite::params![name, id], |r| r.get::<_, i64>(0)).optional()? {
                anyhow::bail!("name is already an identifier of person {other}; merge the two people instead");
            }
            let old: String = tx
                .query_row("SELECT name FROM people WHERE id=?1", [id], |r| r.get(0))
                .with_context(|| format!("speaker {id} not found"))?;
            tx.execute("UPDATE people SET name=?1 WHERE id=?2", rusqlite::params![name, id])?;
            // The new name may have been one of this person's name identifiers; it is the name now.
            tx.execute("DELETE FROM person_identifiers WHERE person_id=?1 AND kind='name' AND value=?2", rusqlite::params![id, name])?;
            // The old name stays resolvable: a later meeting that shows it lands on the same person.
            naming::record_name(tx, id, &old, "manual")?;
            Ok(())
        })
    }

    /// Delete a speaker; its historical segments fall back to the Unknown
    /// Speaker so no dangling reference remains (FR-12 AC).
    pub fn delete_speaker(&self, id: i64) -> Result<()> {
        anyhow::ensure!(
            id != self.unknown_speaker_id,
            "cannot delete the Unknown Speaker"
        );
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        tx.execute("UPDATE segments AS s SET speaker_id=NULL,
            speaker_label=(SELECT 'Speaker ' || c.display_index FROM meeting_speakers c
                WHERE c.meeting_id=s.meeting_id AND c.cluster_key=s.cluster_key)
            WHERE speaker_id=?1 AND cluster_key IS NOT NULL", [id])?;
        // A deleted person must not come back through the automatic naming, so the cluster
        // stays unknown but locked.
        tx.execute("UPDATE meeting_speakers SET speaker_id=NULL, name_source='manual', bound_score=NULL
            WHERE speaker_id=?1", [id])?;
        tx.execute(
            "UPDATE segments SET speaker_id = ?1 WHERE speaker_id = ?2",
            rusqlite::params![self.unknown_speaker_id, id],
        )?;
        tx.execute("DELETE FROM people WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Mark a person as a real person or a shared account (D3): a meeting-room
    /// device or dial-in line whose mic is open behind several people. The
    /// Unknown Speaker stays a plain person because P4 semantics depend on it.
    pub fn set_person_kind(&self, id: i64, kind: &str) -> Result<()> {
        anyhow::ensure!(
            id != self.unknown_speaker_id,
            "cannot change the Unknown Speaker's kind"
        );
        anyhow::ensure!(
            matches!(kind, "person" | "shared"),
            "kind must be 'person' or 'shared'"
        );
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE people SET kind = ?1 WHERE id = ?2",
            rusqlite::params![kind, id],
        )?;
        anyhow::ensure!(changed == 1, "person {id} not found");
        Ok(())
    }

    /// Mark one person as the local user (`is_self = 1`) or clear it with
    /// `None` (D3). The clear and the set share one transaction so the partial
    /// unique index never sees two self rows at once.
    pub fn set_person_self(&self, id: Option<i64>) -> Result<()> {
        if let Some(id) = id {
            anyhow::ensure!(
                id != self.unknown_speaker_id,
                "the Unknown Speaker cannot be the local user"
            );
        }
        self.transaction(|tx| {
            tx.execute("UPDATE people SET is_self = 0 WHERE is_self = 1", [])?;
            if let Some(id) = id {
                let changed = tx.execute("UPDATE people SET is_self = 1 WHERE id = ?1", [id])?;
                anyhow::ensure!(changed == 1, "person {id} not found");
            }
            Ok(())
        })
    }

    fn lock_conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.lock_conn()
    }
}

fn row_to_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<MeetingSummary> {
    Ok(MeetingSummary {
        id: row.get(0)?,
        mode: row.get(1)?,
        title: row.get(2)?,
        started_at: row.get(3)?,
        ended_at: row.get(4)?,
        segment_count: row.get(5)?,
    })
}

/// Build the `%term%` pattern `search_meetings` feeds to `LIKE ... ESCAPE '\'`:
/// the wildcards `\`, `%` and `_` are escaped so a term only ever matches its
/// literal characters. The term is ASCII-lowercased to line up with
/// `LOWER(m.title)`, which SQLite also folds for ASCII only.
fn like_pattern(term: &str) -> String {
    let mut pattern = String::with_capacity(term.len() + 2);
    pattern.push('%');
    for ch in term.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch.to_ascii_lowercase());
    }
    pattern.push('%');
    pattern
}

/// Parse the `enhanced_summary` JSON column into its typed form; `None`/empty
/// stays `None` and a corrupted payload degrades to `None` with a warning
/// instead of failing the detail read (FR-4).
fn parse_json_column<T: serde::de::DeserializeOwned>(
    raw: &Option<String>,
    column: &str,
    meeting_id: i64,
) -> Option<Vec<T>> {
    let raw = match raw {
        Some(raw) if !raw.trim().is_empty() => raw,
        _ => return None,
    };
    match serde_json::from_str::<Vec<T>>(raw) {
        Ok(value) => Some(value),
        Err(e) => {
            warn!("meeting {meeting_id}: corrupted {column} JSON ignored: {e}");
            None
        }
    }
}

/// Read a meeting's action items from the `resolved_tasks` view (D6): one row
/// per assignee, with the name resolved through the voice-cluster redirects.
/// Each item keeps its `tasks.id`, so the app can edit one row (check, retext,
/// assign) while the detail view reads `task` / `assignee` / `status`; a
/// meeting without tasks reads as `None`.
fn load_action_items(conn: &Connection, meeting_id: i64) -> Result<Option<Vec<ActionItem>>> {
    let mut stmt = conn.prepare(
        "SELECT id, text, assignee_name, status FROM resolved_tasks
         WHERE meeting_id = ?1
         ORDER BY position ASC, id ASC",
    )?;
    let items = stmt
        .query_map([meeting_id], |row| {
            let status: String = row.get(3)?;
            Ok(ActionItem {
                id: row.get(0)?,
                task: row.get(1)?,
                assignee: row.get(2)?,
                status: if status == "done" {
                    ActionItemStatus::Done
                } else {
                    ActionItemStatus::Open
                },
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if items.is_empty() { None } else { Some(items) })
}

/// Read a meeting's recording metadata (D4); `None` when the meeting has no
/// row. A row whose file is gone or unreadable reports `None` too, so the
/// detail view hides playback instead of offering a dead source.
fn load_audio(conn: &Connection, meeting_id: i64) -> Result<Option<AudioRecording>> {
    let audio = conn
        .query_row(
            "SELECT meeting_id, path, codec, sample_rate, channels, duration_ms, bytes, created_at
             FROM listen_audio WHERE meeting_id = ?1",
            [meeting_id],
            |row| {
                Ok(AudioRecording {
                    meeting_id: row.get(0)?,
                    path: row.get(1)?,
                    codec: row.get(2)?,
                    sample_rate: row.get(3)?,
                    channels: row.get(4)?,
                    duration_ms: row.get(5)?,
                    bytes: row.get(6)?,
                    created_at: row.get(7)?,
                })
            },
        )
        .optional()?;
    if let Some(audio) = &audio {
        if !Path::new(&audio.path).is_file() {
            warn!(
                "meeting {meeting_id}: recording {} is missing; reporting no audio",
                audio.path
            );
            return Ok(None);
        }
    }
    Ok(audio)
}

/// Remove a recording file, ignoring a file that is already gone; a real
/// failure is logged because the row that named it is about to disappear.
fn remove_recording_file(path: &str) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!("failed to remove recording {path}: {e}"),
    }
}

/// The D6 debt queries only make sense once the local user is marked with
/// `is_self`; a missing flag is an explicit error, never an empty list.
fn ensure_self_marked(conn: &Connection) -> Result<()> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM people WHERE is_self = 1)",
        [],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        marked,
        "no local user is marked; mark yourself on the Speakers page first"
    );
    Ok(())
}

/// Map one `resolved_tasks` debt row to its typed form.
fn task_debt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskDebt> {
    Ok(TaskDebt {
        id: row.get(0)?,
        meeting_id: row.get(1)?,
        text: row.get(2)?,
        assignee: row.get(3)?,
        requester: row.get(4)?,
        due_at: row.get(5)?,
    })
}

/// A person's `name` and `email` identifiers (D4). Phone, wechat and voice data
/// stay out of the People page, so they are never selected here.
fn identifiers_of(conn: &Connection, person_id: i64) -> Result<Vec<PersonIdentifier>> {
    let mut stmt = conn.prepare(
        "SELECT kind, value FROM person_identifiers
         WHERE person_id = ?1 AND kind IN ('name', 'email')
         ORDER BY kind, value",
    )?;
    let rows = stmt.query_map([person_id], |row| {
        Ok(PersonIdentifier {
            kind: row.get(0)?,
            value: row.get(1)?,
        })
    })?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// Companies a person works at, from the `person_companies` view (D5).
fn companies_of(conn: &Connection, person_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT domain FROM person_companies WHERE person_id = ?1 ORDER BY domain",
    )?;
    let rows = stmt.query_map([person_id], |row| row.get::<_, String>(0))?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// Meetings a person joined (D5), read from the participation table so a
/// meeting they stayed silent in still shows. Most recent first.
fn meetings_of(conn: &Connection, person_id: i64) -> Result<Vec<MeetingSummary>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id)
         FROM meeting_participants mp
         JOIN meetings m ON m.id = mp.meeting_id
         WHERE mp.person_id = ?1
         ORDER BY m.started_at DESC",
    )?;
    let rows = stmt.query_map([person_id], row_to_summary)?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// A person's open action items in either direction (D6): assigned to them or
/// requested by them, read from `resolved_tasks` so a task keeps up when the
/// speaker it points at is later named or merged.
fn tasks_of(conn: &Connection, person_id: i64) -> Result<Vec<TaskDebt>> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.meeting_id, t.text, t.assignee_name, t.requester_name, t.due_at
         FROM resolved_tasks t
         WHERE t.status = 'open'
           AND (t.assignee_person_id = ?1 OR t.requester_person_id = ?1)
         ORDER BY t.meeting_id DESC, t.position ASC, t.id ASC",
    )?;
    let rows = stmt.query_map([person_id], task_debt_row)?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// People who share meetings with `person` (D5): most meetings first, most
/// recent as the tiebreak. Shared accounts and the local user are left out.
fn cooccurrences_of(conn: &Connection, person_id: i64, limit: usize) -> Result<Vec<PersonCooccurrence>> {
    let mut stmt = conn.prepare(
        "SELECT b.person_id, p.name, count(*) AS meetings, max(m.started_at) AS last_met
         FROM meeting_participants a
         JOIN meeting_participants b ON b.meeting_id = a.meeting_id AND b.person_id <> a.person_id
         JOIN meetings m ON m.id = a.meeting_id
         JOIN people p ON p.id = b.person_id AND p.kind = 'person' AND p.is_self = 0
         WHERE a.person_id = ?1
         GROUP BY b.person_id ORDER BY meetings DESC, last_met DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![person_id, limit as i64], |row| {
        Ok(PersonCooccurrence {
            person_id: row.get(0)?,
            name: row.get(1)?,
            meetings: row.get(2)?,
            last_met: row.get(3)?,
        })
    })?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

fn ensure_unknown_speaker(conn: &Connection) -> Result<i64> {
    conn.execute(
        "INSERT INTO people (name) VALUES (?1) ON CONFLICT(name) DO NOTHING",
        [UNKNOWN_SPEAKER],
    )?;
    conn.query_row(
        "SELECT id FROM people WHERE name = ?1",
        [UNKNOWN_SPEAKER],
        |row| row.get(0),
    )
    .context("fetch Unknown Speaker id")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_meeting(conn: &Connection, mode: &str) -> i64 {
        conn.execute(
            "INSERT INTO meetings (mode, title, started_at) VALUES (?1, 't', 1)",
            [mode],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_segment(conn: &Connection, meeting_id: i64, speaker_id: i64, text: &str) -> i64 {
        conn.execute(
            "INSERT INTO segments (meeting_id, speaker_id, start_ms, end_ms, text)
             VALUES (?1, ?2, 0, 1, ?3)",
            rusqlite::params![meeting_id, speaker_id, text],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn fts_count(conn: &Connection, query: &str) -> i64 {
        conn.query_row(
            "SELECT count(*) FROM segments_fts WHERE segments_fts MATCH ?1",
            [query],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn schema_contains_all_tables_and_triggers() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let conn = mgr.conn();
        for name in [
            "meetings",
            "people",
            "person_identifiers",
            "public_mail_domains",
            "meeting_participants",
            "segments",
            "segments_fts",
            "voice_profiles",
            "meeting_speaker_centroids",
            "listen_audio",
            "segment_highlights",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "table {name} missing");
        }
        for name in ["resolved_listen_segments", "person_companies"] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'view' AND name = ?1",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "view {name} missing");
        }
        for name in ["segments_fts_insert", "segments_fts_delete", "segments_fts_update"] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                    [name],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "trigger {name} missing");
        }
    }

    #[test]
    fn unknown_speaker_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let first = StorageManager::open_at(&path).unwrap();
        let second = StorageManager::open_at(&path).unwrap();
        assert_eq!(first.unknown_speaker_id(), second.unknown_speaker_id());
        let n: i64 = second
            .conn()
            .query_row("SELECT count(*) FROM people", [], |row| row.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn meeting_delete_cascades_segments_and_fts() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let conn = mgr.conn();
        let meeting = insert_meeting(&conn, "meeting");
        let sid = mgr.unknown_speaker_id();
        insert_segment(&conn, meeting, sid, "hello world");
        insert_segment(&conn, meeting, sid, "second line");
        assert_eq!(fts_count(&conn, "hello"), 1);
        assert_eq!(fts_count(&conn, "second"), 1);
        conn.execute("DELETE FROM meetings WHERE id = ?1", [meeting]).unwrap();
        let segments: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(segments, 0, "segments must cascade with their meeting");
        assert_eq!(fts_count(&conn, "hello"), 0, "FTS index must be cleaned up");
    }

    #[test]
    fn speaker_delete_falls_back_to_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (alice, meeting) = {
            let conn = mgr.conn();
            conn.execute("INSERT INTO people (name) VALUES ('Alice')", [])
                .unwrap();
            let alice = conn.last_insert_rowid();
            let meeting = insert_meeting(&conn, "meeting");
            insert_segment(&conn, meeting, alice, "from alice");
            insert_segment(&conn, meeting, unknown, "already unknown");
            (alice, meeting)
        };
        mgr.delete_speaker(alice).unwrap();
        let conn = mgr.conn();
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM segments WHERE speaker_id = ?1",
                [unknown],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(n, 2, "Alice's segments must re-point to Unknown Speaker");
        let n: i64 = conn
            .query_row("SELECT count(*) FROM people", [], |row| row.get(0))
            .unwrap();
        assert_eq!(n, 1);
        drop(conn);
        assert!(
            mgr.delete_speaker(unknown).is_err(),
            "the Unknown Speaker must not be deletable"
        );
        mgr.delete_meeting(meeting).unwrap();
        let conn = mgr.conn();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    fn kind_of(mgr: &StorageManager, id: i64) -> String {
        mgr.conn()
            .query_row("SELECT kind FROM people WHERE id = ?1", [id], |r| r.get(0))
            .unwrap()
    }

    fn self_rows(mgr: &StorageManager) -> Vec<i64> {
        let conn = mgr.conn();
        let mut stmt = conn.prepare("SELECT id FROM people WHERE is_self = 1 ORDER BY id").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn person_kind_and_self_markers_are_writable_and_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let alice = mgr.ensure_speaker("Alice").unwrap();
        let bob = mgr.ensure_speaker("Bob").unwrap();

        // kind starts as a real person, flips to a shared account and back; any
        // other value is rejected.
        assert_eq!(kind_of(&mgr, alice), "person");
        mgr.set_person_kind(alice, "shared").unwrap();
        assert_eq!(kind_of(&mgr, alice), "shared");
        mgr.set_person_kind(alice, "person").unwrap();
        assert_eq!(kind_of(&mgr, alice), "person");
        assert!(mgr.set_person_kind(alice, "device").is_err());

        // is_self keeps at most one row: a new one clears the previous, None clears.
        mgr.set_person_self(Some(alice)).unwrap();
        assert_eq!(self_rows(&mgr), vec![alice]);
        mgr.set_person_self(Some(bob)).unwrap();
        assert_eq!(self_rows(&mgr), vec![bob]);
        mgr.set_person_self(None).unwrap();
        assert!(self_rows(&mgr).is_empty());

        // The Unknown Speaker and unknown ids are explicit errors, not silent no-ops.
        let unknown = mgr.unknown_speaker_id();
        assert!(mgr.set_person_kind(unknown, "shared").is_err());
        assert!(mgr.set_person_self(Some(unknown)).is_err());
        assert!(mgr.set_person_kind(9999, "shared").is_err());
        assert!(mgr.set_person_self(Some(9999)).is_err());
    }

    fn emails_of(mgr: &StorageManager, id: i64) -> Vec<String> {
        mgr.list_speakers()
            .unwrap()
            .into_iter()
            .find(|p| p.id == id)
            .unwrap()
            .emails
    }

    /// Emails are hand-entered identifiers (D4): stored trimmed and lowercased,
    /// globally unique, and only the owner may hold one. A clash asks for a merge.
    #[test]
    fn person_emails_are_normalized_unique_and_removable() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let alice = mgr.ensure_speaker("Alice").unwrap();
        let bob = mgr.ensure_speaker("Bob").unwrap();

        mgr.add_person_email(alice, "  Alice@Example.COM ").unwrap();
        mgr.add_person_email(alice, "alice@work.com").unwrap();
        assert_eq!(emails_of(&mgr, alice), ["alice@example.com", "alice@work.com"]);

        // Re-adding the person's own address is a no-op, never a duplicate.
        mgr.add_person_email(alice, "alice@example.com").unwrap();
        assert_eq!(emails_of(&mgr, alice).len(), 2);

        // A malformed address never reaches the table.
        assert!(mgr.add_person_email(alice, "not-an-email").is_err());
        assert!(mgr.add_person_email(bob, "ada@").is_err());

        // An address another person already holds asks for a merge (never a move).
        let error = mgr.add_person_email(bob, "alice@example.com").unwrap_err().to_string();
        assert!(error.contains("merge"), "{error}");
        assert!(emails_of(&mgr, bob).is_empty());

        // Removing detaches case-insensitively, and the Unknown Speaker has none.
        mgr.remove_person_email(alice, "ALICE@example.com").unwrap();
        assert_eq!(emails_of(&mgr, alice), ["alice@work.com"]);
        assert!(mgr.add_person_email(mgr.unknown_speaker_id(), "x@y.com").is_err());
    }

    /// Companies come from email domains (D5): the public-mail seed is left out,
    /// the same domain counts once, and one person may have several.
    #[test]
    fn person_companies_derive_from_email_domains() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let alice = mgr.ensure_speaker("Alice").unwrap();
        let bob = mgr.ensure_speaker("Bob").unwrap();

        mgr.add_person_email(alice, "alice@corp.com").unwrap();
        mgr.add_person_email(alice, "alice@CORP.com").unwrap(); // same domain, same person
        mgr.add_person_email(alice, "alice@vendor.io").unwrap();
        mgr.add_person_email(alice, "alice@gmail.com").unwrap(); // public mail, no company
        assert_eq!(mgr.person_companies(alice).unwrap(), ["corp.com", "vendor.io"]);

        assert!(mgr.person_companies(bob).unwrap().is_empty());
    }

    /// Co-occurrence is computed from the participants table (D5): shared
    /// accounts and the local user are left out, most meetings first.
    #[test]
    fn person_cooccurrences_skip_shared_accounts_and_the_local_user() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let me = mgr.ensure_speaker("Me").unwrap();
        let alice = mgr.ensure_speaker("Alice").unwrap();
        let bob = mgr.ensure_speaker("Bob").unwrap();
        let room = mgr.ensure_speaker("Meeting Room").unwrap();
        mgr.set_person_self(Some(me)).unwrap();
        mgr.set_person_kind(room, "shared").unwrap();

        // Alice is in both meetings, Bob in the later one; the room account is in both.
        let first = mgr.create_active_meeting("meeting", "one", 1_000).unwrap();
        let second = mgr.create_active_meeting("meeting", "two", 2_000).unwrap();
        for (meeting, attendees) in [(first, vec![me, alice, room]), (second, vec![me, alice, bob, room])] {
            for person in attendees {
                mgr.conn()
                    .execute(
                        "INSERT INTO meeting_participants (meeting_id, person_id, source)
                         VALUES (?1, ?2, 'roster')",
                        rusqlite::params![meeting, person],
                    )
                    .unwrap();
            }
        }

        let listed: Vec<(String, i64, i64)> = mgr
            .person_cooccurrences(me, 10)
            .unwrap()
            .into_iter()
            .map(|c| (c.name, c.meetings, c.last_met))
            .collect();
        assert_eq!(listed, [("Alice".into(), 2, 2_000), ("Bob".into(), 1, 2_000)]);
    }

    /// The People page list (4.2) carries companies, participation and open-task
    /// counts in one pass, and a merge folds the absorbed person's participation
    /// into the survivor so a meeting they only sat in silently still lists them.
    #[test]
    fn list_people_reports_companies_meetings_and_open_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let ben = mgr.ensure_speaker("Ben").unwrap();
        mgr.add_person_email(ada, "ada@corp.com").unwrap();
        mgr.add_person_email(ada, "ada@gmail.com").unwrap(); // public mail, no company

        let first = mgr.create_active_meeting("meeting", "one", 1_000).unwrap();
        let second = mgr.create_active_meeting("meeting", "two", 2_000).unwrap();
        let third = mgr.create_active_meeting("meeting", "three", 3_000).unwrap();
        for (meeting, attendees) in [
            (first, vec![ada]),
            (second, vec![ada, ben]),
            (third, vec![ben]),
        ] {
            for person in attendees {
                mgr.conn()
                    .execute(
                        "INSERT INTO meeting_participants (meeting_id, person_id, source)
                         VALUES (?1, ?2, 'roster')",
                        rusqlite::params![meeting, person],
                    )
                    .unwrap();
            }
        }
        {
            let conn = mgr.conn();
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position)
                 VALUES (?1, 'k0', 'send recap', ?2, 'open', 0)",
                rusqlite::params![first, ada],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position)
                 VALUES (?1, 'k1', 'old thing', ?2, 'done', 1)",
                rusqlite::params![first, ada],
            )
            .unwrap();
        }

        let rows = mgr.list_people().unwrap();
        let ada_row = rows.iter().find(|p| p.id == ada).unwrap();
        assert_eq!(ada_row.companies, ["corp.com"]);
        assert_eq!(ada_row.meeting_count, 2);
        assert_eq!(ada_row.open_task_count, 1);
        let ben_row = rows.iter().find(|p| p.id == ben).unwrap();
        assert_eq!(ben_row.meeting_count, 2);
        assert_eq!(ben_row.open_task_count, 0);
        assert!(ben_row.companies.is_empty());

        // Ben's participation moves onto Ada, so Ada now lists his silent meeting too.
        mgr.merge_speakers(ben, ada).unwrap();
        let rows = mgr.list_people().unwrap();
        assert_eq!(rows.iter().find(|p| p.id == ada).unwrap().meeting_count, 3);
    }

    /// The People page detail (4.2) reads meetings from participation (a silent
    /// meeting still shows), open action items in either direction, identifiers
    /// and co-attendees under one lock.
    #[test]
    fn person_detail_lists_silent_meetings_tasks_and_coattendees() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let ben = mgr.ensure_speaker("Ben").unwrap();
        mgr.add_person_email(ada, "ada@corp.com").unwrap();

        let meeting = mgr.create_active_meeting("meeting", "silent", 1_000).unwrap();
        // Ada is a participant but has no segment: she stayed silent the whole meeting.
        for person in [ada, ben] {
            mgr.conn()
                .execute(
                    "INSERT INTO meeting_participants (meeting_id, person_id, source)
                     VALUES (?1, ?2, 'roster')",
                    rusqlite::params![meeting, person],
                )
                .unwrap();
        }
        mgr.conn()
            .execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, requester_id, status, position)
                 VALUES (?1, 'k0', 'ada owes', ?2, ?3, 'open', 0)",
                rusqlite::params![meeting, ada, ben],
            )
            .unwrap();

        let detail = mgr.person_detail(ada).unwrap();
        assert_eq!(detail.name, "Ada");
        assert_eq!(detail.companies, ["corp.com"]);
        assert_eq!(
            detail
                .identifiers
                .iter()
                .filter(|i| i.kind == "email")
                .map(|i| i.value.as_str())
                .collect::<Vec<_>>(),
            ["ada@corp.com"],
        );
        // Participation, not speech, decides which meetings show.
        assert_eq!(
            detail.meetings.iter().map(|m| m.id).collect::<Vec<_>>(),
            [meeting],
        );
        assert_eq!(detail.tasks.len(), 1);
        assert_eq!(
            detail.cooccurrences.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Ben"],
        );
    }

    /// The merge preview (4.2) reports the meetings and identifiers a confirm
    /// dialog will show before the merge runs.
    #[test]
    fn merge_preview_counts_meetings_and_identifiers() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let ben = mgr.ensure_speaker("Ben").unwrap();
        mgr.add_person_email(ben, "ben@corp.com").unwrap();
        let meeting = mgr.create_active_meeting("meeting", "one", 1_000).unwrap();
        mgr.conn()
            .execute(
                "INSERT INTO meeting_participants (meeting_id, person_id, source)
                 VALUES (?1, ?2, 'roster')",
                rusqlite::params![meeting, ben],
            )
            .unwrap();

        let preview = mgr.merge_preview(ben, ada).unwrap();
        assert_eq!(preview.from_name, "Ben");
        assert_eq!(preview.into_name, "Ada");
        assert_eq!(preview.meetings, 1);
        assert_eq!(preview.identifiers, 1);
        assert!(mgr.merge_preview(ada, ada).is_err());
    }

    fn segment(text: &str, start_ms: i64) -> SegmentInput {
        SegmentInput {
            speaker_id: None,
            start_ms,
            end_ms: start_ms + 1000,
            text: text.to_string(),
            chapter_title: None,
            is_overlapping: false,
        }
    }

    #[test]
    fn save_list_get_roundtrip_interleaves_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting(
                "meeting",
                "2026-09-18 14:30",
                1000,
                60_000,
                &[
                    segment("from the far side", 4000),
                    segment("my own words", 2000),
                    segment("later reply", 9000),
                ],
            )
            .unwrap();

        let list = mgr.list_meetings().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id);
        assert_eq!(list[0].segment_count, 3);
        assert_eq!(list[0].ended_at, Some(60_000));

        let detail = mgr.get_meeting(id).unwrap().unwrap();
        // Segments must interleave by capture time, not insertion order (P1).
        let starts: Vec<i64> = detail.segments.iter().map(|s| s.start_ms).collect();
        assert_eq!(starts, vec![2000, 4000, 9000]);
        assert!(detail.segments.iter().all(|s| s.speaker_name.is_none()));
        assert_eq!(mgr.get_meeting(999).unwrap(), None);
    }

    /// Scroll-back paging for the status overlay (FR-5): a page holds the
    /// rows nearest the cursor, strictly older than it, returned oldest first
    /// so the frontend can prepend them in display order.
    #[test]
    fn meeting_segments_before_pages_back_from_a_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        for start in [1000, 2000, 3000, 4000, 5000] {
            mgr.append_meeting_segment(id, &segment(&format!("line {start}"), start))
                .unwrap();
        }
        // Another meeting must never leak into the page.
        let other = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        mgr.append_meeting_segment(other, &segment("foreign", 3500))
            .unwrap();

        let starts = |rows: Vec<StoredSegment>| -> Vec<i64> {
            rows.into_iter().map(|s| s.start_ms).collect()
        };

        // Everything strictly older than the cursor, in display order.
        assert_eq!(
            starts(mgr.meeting_segments_before(id, 4000, 10).unwrap()),
            vec![1000, 2000, 3000]
        );
        // A limited page keeps the rows nearest the cursor, still oldest first.
        assert_eq!(
            starts(mgr.meeting_segments_before(id, 5000, 2).unwrap()),
            vec![3000, 4000]
        );
        // Nothing older than the first row.
        assert!(mgr.meeting_segments_before(id, 1000, 10).unwrap().is_empty());
    }

    #[test]
    fn search_finds_and_delete_cleans_fts() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting(
                "meeting",
                "t",
                0,
                1,
                &[segment("quarterly budget review", 0), segment("hello", 10)],
            )
            .unwrap();

        assert_eq!(mgr.search_meetings("budget").unwrap().len(), 1);
        assert_eq!(mgr.search_meetings("budget review").unwrap().len(), 1);
        assert_eq!(mgr.search_meetings("budget OR").unwrap().len(), 0,
            "user input must never inject FTS5 syntax");
        assert!(mgr.search_meetings("   ").unwrap().is_empty());

        mgr.delete_meeting(id).unwrap();
        assert!(
            mgr.search_meetings("budget").unwrap().is_empty(),
            "FTS index must be cleaned on delete (NFR-4)"
        );
    }

    /// Renaming persists the caller's title and refuses an unknown id instead
    /// of silently doing nothing (task 2.1).
    #[test]
    fn set_meeting_title_updates_and_rejects_unknown_ids() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting("meeting", "2026-01-01 09:00", 0, 1, &[])
            .unwrap();

        mgr.set_meeting_title(id, "Sprint planning").unwrap();
        assert_eq!(mgr.list_meetings().unwrap()[0].title, "Sprint planning");

        assert!(mgr.set_meeting_title(999, "x").is_err());
    }

    /// Titles are searchable alongside transcript text, so a meeting with no
    /// segments is still findable by name, and a rename moves the hit.
    #[test]
    fn search_matches_titles_including_zero_segment_meetings() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let named = mgr
            .save_meeting("meeting", "Quarterly Budget Review", 1000, 2000, &[])
            .unwrap();
        let other = mgr
            .save_meeting("meeting", "1:1 with Dana", 3000, 4000, &[segment("roadmap notes", 0)])
            .unwrap();

        let ids = |rows: Vec<MeetingSummary>| -> Vec<i64> {
            rows.into_iter().map(|m| m.id).collect()
        };

        // Case-insensitive title hit on a zero-segment meeting.
        assert_eq!(ids(mgr.search_meetings("budget").unwrap()), vec![named]);
        // Multi-term AND across the title.
        assert_eq!(ids(mgr.search_meetings("quarterly review").unwrap()), vec![named]);
        // Every term must appear somewhere: an absent term matches nothing.
        assert!(mgr.search_meetings("quarterly roadmap").unwrap().is_empty());
        // Transcript text still matches through FTS.
        assert_eq!(ids(mgr.search_meetings("roadmap").unwrap()), vec![other]);

        // A rename makes the new title searchable and drops the old one.
        mgr.set_meeting_title(named, "Team offsite").unwrap();
        assert_eq!(ids(mgr.search_meetings("offsite").unwrap()), vec![named]);
        assert!(mgr.search_meetings("budget").unwrap().is_empty());
    }

    /// `%` and `_` in a query are literal characters, never LIKE wildcards.
    #[test]
    fn search_treats_like_wildcards_as_literals() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let percent = mgr
            .save_meeting("meeting", "100% done", 1000, 2000, &[])
            .unwrap();
        let plain = mgr
            .save_meeting("meeting", "100 done", 3000, 4000, &[])
            .unwrap();
        let underscore = mgr
            .save_meeting("meeting", "snake_case", 5000, 6000, &[])
            .unwrap();
        let spaces = mgr
            .save_meeting("meeting", "snake case", 7000, 8000, &[])
            .unwrap();

        let only = |query: &str| -> i64 {
            let rows = mgr.search_meetings(query).unwrap();
            assert_eq!(rows.len(), 1, "{query:?} should match exactly one title");
            rows[0].id
        };

        assert_eq!(only("100%"), percent);
        assert_eq!(only("snake_case"), underscore);
        assert_ne!(only("100%"), plain);
        assert_ne!(only("snake_case"), spaces);
    }

    /// Active-row lifecycle (tasks 1.1/2.4): create leaves the row open,
    /// appends land incrementally and stay searchable, and completion is a
    /// one-shot UPDATE that never inserts a second row.
    #[test]
    fn active_meeting_lifecycle_appends_and_completes() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();

        let id = mgr
            .create_active_meeting("meeting", "2026-09-20 10:00", 1000)
            .unwrap();
        // Exactly one row, still unfinished.
        let list = mgr.list_meetings().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id);
        assert_eq!(list[0].ended_at, None);
        assert_eq!(list[0].segment_count, 0);

        // Incremental appends are immediately readable (FR-2) and indexed
        // by FTS like stop-time writes (NFR-4).
        mgr.append_meeting_segment(id, &segment("live update", 1500))
            .unwrap();
        mgr.append_meeting_segment(id, &segment("second live", 4000))
            .unwrap();
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.ended_at, None);
        let starts: Vec<i64> = detail.segments.iter().map(|s| s.start_ms).collect();
        assert_eq!(starts, vec![1500, 4000]);
        assert_eq!(mgr.search_meetings("live").unwrap().len(), 1);

        // Completion updates in place: no duplicate meeting row.
        mgr.complete_meeting(id, 60_000).unwrap();
        let list = mgr.list_meetings().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].ended_at, Some(60_000));
        assert_eq!(list[0].segment_count, 2);
        assert!(mgr.complete_meeting(999, 1).is_err());
    }

    /// Same-speaker continuations merge into the existing row: the row takes
    /// the caller's joined text, end_ms is extended, and the FTS index
    /// follows the UPDATE trigger (NFR-4).
    #[test]
    fn merge_meeting_segment_extends_row_and_fts() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .create_active_meeting("meeting", "t", 0)
            .unwrap();
        let row = mgr
            .append_meeting_segment(id, &segment("first half", 1000))
            .unwrap();
        mgr.merge_meeting_segment(row, "first half second half", 2500)
            .unwrap();

        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.segments.len(), 1);
        let seg = &detail.segments[0];
        assert_eq!(seg.text, "first half second half");
        assert_eq!(seg.end_ms, 2500);
        assert_eq!(mgr.search_meetings("second half").unwrap().len(), 1);
        assert!(mgr.merge_meeting_segment(9999, "x", 1).is_err());
    }

    /// Cancelling discards the active row and every segment written for it
    /// (task 1.4) through the existing cascade delete.
    #[test]
    fn cancel_delete_removes_active_row_and_segments() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .create_active_meeting("meeting", "t", 0)
            .unwrap();
        mgr.append_meeting_segment(id, &segment("doomed words", 10))
            .unwrap();
        mgr.delete_meeting(id).unwrap();
        assert!(mgr.get_meeting(id).unwrap().is_none());
        assert!(mgr.search_meetings("doomed").unwrap().is_empty());
        let conn = mgr.conn();
        let segments: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(segments, 0, "cancel must leave no orphaned segments");
    }

    /// A fresh database is built straight from the baseline (D2/D10): the
    /// Granola columns and the public-domain seed are in place, and there is
    /// no `user_version` to track.
    #[test]
    fn fresh_database_reaches_latest_schema() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let conn = mgr.conn();
        for column in [
            "user_scratchpad",
            "enhanced_summary",
            "calendar_event_id",
            "folder_id",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM pragma_table_info('meetings') WHERE name = ?1",
                    [column],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "column meetings.{column} missing");
        }
        // Stage C moved action items out of a JSON column into the `tasks`
        // table, so `meetings.action_items` must be gone from the baseline.
        let action_items: i64 = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('meetings') WHERE name = 'action_items'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(action_items, 0, "meetings.action_items must be dropped");
        // The `tasks` table and its `resolved_tasks` read view carry the
        // action items now (3.1).
        for (kind, name) in [("table", "tasks"), ("view", "resolved_tasks")] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type = ?1 AND name = ?2",
                    [kind, name],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "{kind} {name} missing");
        }
        // The baseline seeds public mail domains with `INSERT OR IGNORE`, so a
        // second open does not duplicate them.
        let seeded: i64 = conn
            .query_row("SELECT count(*) FROM public_mail_domains", [], |row| row.get(0))
            .unwrap();
        assert_eq!(seeded, 20, "public mail domains must be seeded once");
    }

    /// The email `CHECK` is the trust boundary for identifiers: a value without
    /// a non-empty local part and domain never reaches the table.
    #[test]
    fn invalid_email_identifier_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let conn = mgr.conn();
        let person = mgr.unknown_speaker_id();
        let insert = |value: &str| {
            conn.execute(
                "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen)
                 VALUES (?1, 'email', ?2, 'manual', 0)",
                rusqlite::params![person, value],
            )
        };
        assert!(insert("ada@example.com").is_ok());
        for bad in ["", "ada", "@example.com", "ada@"] {
            assert!(insert(bad).is_err(), "{bad} must be rejected");
        }
    }

    /// Reopening an existing populated database is a no-op on its objects: the
    /// history survives a second open (D2/D10, no versioned migration).
    #[test]
    fn existing_database_opens_without_rebuilding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let meeting_id = {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(BASELINE_SCHEMA_SQL).unwrap();
            conn.execute(
                "INSERT INTO meetings (mode, title, started_at, ended_at)
                 VALUES ('meeting', 'legacy', 111, 222)",
                [],
            )
            .unwrap();
            let meeting_id = conn.last_insert_rowid();
            conn.execute("INSERT INTO people (name) VALUES ('Alice')", [])
                .unwrap();
            let person_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO segments (meeting_id, speaker_id, start_ms, end_ms, text)
                 VALUES (?1, ?2, 5, 9, 'legacy words')",
                rusqlite::params![meeting_id, person_id],
            )
            .unwrap();
            meeting_id
        };

        let mgr = StorageManager::open_at(&path).unwrap();
        let detail = mgr.get_meeting(meeting_id).unwrap().unwrap();
        assert_eq!(detail.title, "legacy");
        assert_eq!(detail.started_at, 111);
        assert_eq!(detail.ended_at, Some(222));
        assert_eq!(detail.segments.len(), 1);
        assert_eq!(detail.segments[0].text, "legacy words");
        assert_eq!(detail.segments[0].speaker_name.as_deref(), Some("Alice"));
        // New Granola columns are NULL for rows written before they existed (FR-2 AC).
        assert_eq!(detail.user_scratchpad, None);
        assert_eq!(detail.enhanced_summary, None);
        assert_eq!(detail.action_items, None);
        assert_eq!(detail.calendar_event_id, None);
        assert_eq!(detail.folder_id, None);
        // And history search still works after reopening.
        assert_eq!(mgr.search_meetings("legacy words").unwrap().len(), 1);
    }

    /// A task that points at a voice cluster reads its assignee through
    /// `resolved_tasks` (3.2): the name follows the cluster as the user names
    /// it or merges it into another, with the "Speaker N" label as the
    /// fallback while it is unnamed.
    #[test]
    fn task_assignee_follows_the_speaker_cluster() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "one", 0).unwrap();
        let add = |key: &str, index: usize| {
            mgr.transaction(|tx| {
                let c = Cluster::ensure(tx, id, key, index)?;
                Cluster::write_segment(tx, id, &segment("words", index as i64), Some(&c), None)
            })
            .unwrap();
        };
        add("s0", 1);
        add("s1", 2);
        let insert = |item_key: &str, key: &str, position: i64| {
            mgr.conn()
                .execute(
                    "INSERT INTO tasks (meeting_id, item_key, text, assignee_cluster_key, position)
                     VALUES (?1, ?2, 'do the thing', ?3, ?4)",
                    rusqlite::params![id, item_key, key, position],
                )
                .unwrap();
        };
        let assignee = |n: usize| {
            mgr.get_meeting(id).unwrap().unwrap().action_items.unwrap()[n]
                .assignee
                .clone()
        };
        insert("a", "s0", 0);
        insert("b", "s1", 1);
        // Unnamed clusters fall back to their "Speaker N" labels.
        assert_eq!(assignee(0).as_deref(), Some("Speaker 1"));
        assert_eq!(assignee(1).as_deref(), Some("Speaker 2"));
        // Naming the cluster makes its task follow without a rewrite.
        mgr.rename_meeting_speaker(id, "s0", "Ada", None).unwrap();
        assert_eq!(assignee(0).as_deref(), Some("Ada"));
        // Merging s1 into s0 redirects its task to the survivor's name.
        mgr.merge_meeting_speakers(id, "s1", "s0").unwrap();
        assert_eq!(assignee(1).as_deref(), Some("Ada"));
    }

    /// The app's manual task edits (FR-9): check-off, retext and person
    /// assignment all target the row's `id` and never touch the AI-owned
    /// `item_key`, so an MCP rewrite still matches the row; an unknown id is an
    /// explicit error.
    #[test]
    fn task_manual_edits_keep_the_item_key() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "one", 0).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let task_id = {
            let conn = mgr.conn();
            conn.execute(
                "INSERT INTO tasks
                    (meeting_id, item_key, text, assignee_cluster_key, status, position)
                 VALUES (?1, 'k0', 'send recap', 's0', 'open', 0)",
                [id],
            )
            .unwrap();
            conn.last_insert_rowid()
        };

        mgr.set_task_status(task_id, true).unwrap();
        mgr.set_task_text(task_id, "send the recap").unwrap();
        mgr.set_task_assignee(task_id, Some(ada)).unwrap();

        let item = mgr.get_meeting(id).unwrap().unwrap().action_items.unwrap().remove(0);
        assert_eq!(item.id, task_id);
        assert_eq!(item.task, "send the recap");
        assert_eq!(item.assignee.as_deref(), Some("Ada"));
        assert_eq!(item.status, ActionItemStatus::Done);
        // The AI identity is untouched, so a later MCP rewrite still matches it.
        let key: String = mgr
            .conn()
            .query_row("SELECT item_key FROM tasks WHERE id = ?1", [task_id], |row| row.get(0))
            .unwrap();
        assert_eq!(key, "k0");

        // Clearing the assignee reads back as unassigned; an unknown id errors.
        mgr.set_task_assignee(task_id, None).unwrap();
        let cleared = mgr.get_meeting(id).unwrap().unwrap().action_items.unwrap().remove(0);
        assert_eq!(cleared.assignee, None);
        assert!(mgr.set_task_status(999, true).is_err());
        assert!(mgr.set_task_text(999, "x").is_err());
        assert!(mgr.set_task_assignee(999, Some(ada)).is_err());
    }

    /// The D6 debt queries split open tasks by direction around the local
    /// user and refuse to answer before anyone is marked as `is_self` (3.5).
    #[test]
    fn task_debt_queries_need_a_self_and_split_by_direction() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "one", 0).unwrap();
        let alice = mgr.ensure_speaker("Alice").unwrap();
        let bob = mgr.ensure_speaker("Bob").unwrap();
        let insert = |item_key: &str, text: &str, assignee: Option<i64>, requester: Option<i64>,
                      status: &str, position: i64| {
            mgr.conn()
                .execute(
                    "INSERT INTO tasks
                        (meeting_id, item_key, text, assignee_id, requester_id, status, position)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![id, item_key, text, assignee, requester, status, position],
                )
                .unwrap();
        };
        insert("a", "write the recap", Some(alice), Some(bob), "open", 0);
        insert("b", "send the deck", Some(bob), Some(alice), "open", 1);
        insert("c", "book the room", Some(alice), Some(alice), "open", 2);
        insert("d", "old thing", Some(bob), Some(alice), "done", 3);
        // Undefined without a local user: an explicit error, never empty.
        assert!(mgr.tasks_i_owe().is_err());
        assert!(mgr.tasks_owed_to_me().is_err());
        mgr.set_person_self(Some(alice)).unwrap();
        let i_owe = mgr.tasks_i_owe().unwrap();
        assert_eq!(
            i_owe.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            ["write the recap", "book the room"],
        );
        assert_eq!(i_owe[0].assignee.as_deref(), Some("Alice"));
        assert_eq!(i_owe[0].requester.as_deref(), Some("Bob"));
        // A task assigned back to the local user is not owed to them, and
        // closed tasks drop out of both directions.
        let owed = mgr.tasks_owed_to_me().unwrap();
        assert_eq!(
            owed.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            ["send the deck"],
        );
        assert_eq!(owed[0].assignee.as_deref(), Some("Bob"));
        assert_eq!(owed[0].requester.as_deref(), Some("Alice"));
    }

    #[test]
    fn cluster_edits_are_atomic_and_person_names_resolve_across_meetings() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let a = mgr.create_active_meeting("meeting", "one", 0).unwrap();
        let b = mgr.create_active_meeting("meeting", "two", 0).unwrap();
        let add = |meeting, key, index| mgr.transaction(|tx| {
            let c = Cluster::ensure(tx, meeting, key, index)?;
            Cluster::write_segment(tx, meeting, &segment("words", index as i64), Some(&c), None)
        }).unwrap();
        let names = |id| mgr.get_meeting(id).unwrap().unwrap().segments.into_iter()
            .map(|s| s.speaker_name.unwrap()).collect::<Vec<_>>();
        add(a, "s0", 1);
        add(a, "s1", 2);
        add(b, "s0", 1);
        assert_eq!(names(a), ["Speaker 1", "Speaker 2"]);
        let ada = mgr.ensure_speaker("Ada").unwrap();
        mgr.rename_meeting_speaker(a, "s0", "Ada", None).unwrap();
        mgr.rename_meeting_speaker(b, "s0", "Ada", None).unwrap();
        mgr.rename_speaker(ada, "Ada Lovelace").unwrap();
        assert_eq!(mgr.meeting_speaker(a, "s0").unwrap().name_source.as_deref(), Some("manual"));
        assert_eq!(names(a), ["Ada Lovelace", "Speaker 2"]);
        assert_eq!(names(b), ["Ada Lovelace"]);

        mgr.conn().execute_batch("CREATE TRIGGER reject_update BEFORE UPDATE ON segments
            BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
        assert!(mgr.rename_meeting_speaker(a, "s1", "Rolled back", None).is_err());
        assert!(mgr.merge_meeting_speakers(a, "s1", "s0").is_err());
        assert!(!mgr.list_speakers().unwrap().iter().any(|p| p.name == "Rolled back"));
        assert_eq!(mgr.list_meeting_speakers(a).unwrap().len(), 2);
        assert_eq!(names(a), ["Ada Lovelace", "Speaker 2"]);
        mgr.conn().execute_batch("DROP TRIGGER reject_update").unwrap();
        mgr.merge_meeting_speakers(a, "s1", "s0").unwrap();
        let rewrite = ("s0".to_string(), "s2".to_string(), 3);
        assert!(mgr.rewrite_cluster_keys(a, &[rewrite.clone(), ("bad".into(), "s3".into(), 4)]).is_err());
        assert_eq!(mgr.list_meeting_speakers(a).unwrap()[0].cluster_key, "s0");
        mgr.rewrite_cluster_keys(a, &[rewrite]).unwrap();
        add(a, "s1", 2);
        assert_eq!(mgr.list_meeting_speakers(a).unwrap().len(), 1);
        assert_eq!(mgr.meeting_speaker(a, "s1").unwrap().cluster_key, "s2");
        assert_eq!(mgr.conn().query_row("SELECT count(*) FROM segments WHERE meeting_id=?1 AND cluster_key='s2'",
            [a], |r| r.get::<_, i64>(0)).unwrap(), 3);
        assert_eq!(names(a), ["Ada Lovelace", "Ada Lovelace", "Ada Lovelace"]);
        let grace = mgr.ensure_speaker("Grace").unwrap();
        assert!(mgr.rename_speaker(ada, "Grace").unwrap_err().to_string().contains("merge"));
        mgr.merge_speakers(ada, grace).unwrap();
        assert_eq!(names(a), ["Grace", "Grace", "Grace"]);
        assert_eq!(names(b), ["Grace"]);
    }

    /// Scratchpad set/clear via the storage method, with unknown ids an
    /// explicit error (FR-4/FR-5).
    #[test]
    fn scratchpad_set_clear_and_unknown_id() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();

        mgr.set_meeting_scratchpad(id, Some("pricing concerns".into()))
            .unwrap();
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.user_scratchpad.as_deref(), Some("pricing concerns"));

        mgr.set_meeting_scratchpad(id, None).unwrap();
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.user_scratchpad, None);

        assert!(mgr.set_meeting_scratchpad(999, Some("x".into())).is_err());
    }

    fn section(title: &str, content: &str) -> SummarySection {
        SummarySection { title: title.into(), content: content.into() }
    }

    /// Summary CAS (FR-3): a write lands only when the stored value still
    /// equals `base`; empty sections store NULL and unknown ids error.
    #[test]
    fn summary_cas_write_match_and_store_null() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let base = vec![section("Decisions", "Ship v2")];

        // Stored NULL compares as []: matching base writes through.
        assert!(mgr.set_meeting_summary(id, &[], &base).unwrap());
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.enhanced_summary, Some(base.clone()));

        // Matching base replaces the value compactly, like the MCP server.
        let updated = vec![section("Decisions", "Ship v2"), section("Risks", "None")];
        assert!(mgr.set_meeting_summary(id, &base, &updated).unwrap());
        {
            let conn = mgr.conn();
            let raw: String = conn
                .query_row(
                    "SELECT enhanced_summary FROM meetings WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                raw,
                r#"[{"title":"Decisions","content":"Ship v2"},{"title":"Risks","content":"None"}]"#
            );
        }

        // Empty sections clear the column to NULL.
        assert!(mgr.set_meeting_summary(id, &updated, &[]).unwrap());
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.enhanced_summary, None);
    }

    /// Summary CAS (FR-3): a stale base (an MCP agent wrote in between)
    /// rejects the write without touching the stored value.
    #[test]
    fn summary_cas_rejects_stale_base() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let base = vec![section("Decisions", "Ship v2")];
        mgr.set_meeting_summary(id, &[], &base).unwrap();

        // The MCP server whole-replaces with a newer value.
        let agent_write = vec![section("Decisions", "Ship v3")];
        {
            let conn = mgr.conn();
            conn.execute(
                "UPDATE meetings SET enhanced_summary = ?1 WHERE id = ?2",
                rusqlite::params![serde_json::to_string(&agent_write).unwrap(), id],
            )
            .unwrap();
        }

        let edited = vec![section("Decisions", "Ship v2, edited")];
        assert!(
            !mgr.set_meeting_summary(id, &base, &edited).unwrap(),
            "stale base must not write"
        );
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(
            detail.enhanced_summary,
            Some(agent_write),
            "the agent's newer write must survive"
        );
    }

    /// Summary CAS (FR-3): corrupted stored JSON never matches any base,
    /// including the empty one, so a stale view cannot clobber a payload
    /// it cannot parse; stored whitespace-only compares as [].
    #[test]
    fn summary_cas_never_matches_corrupted_json() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        {
            let conn = mgr.conn();
            conn.execute(
                "UPDATE meetings SET enhanced_summary = ?1 WHERE id = ?2",
                rusqlite::params!["[{not json", id],
            )
            .unwrap();
        }
        assert!(!mgr.set_meeting_summary(id, &[], &[]).unwrap());
        assert!(!mgr.set_meeting_summary(id, &[section("t", "c")], &[]).unwrap());

        {
            let conn = mgr.conn();
            conn.execute(
                "UPDATE meetings SET enhanced_summary = ?1 WHERE id = ?2",
                rusqlite::params!["   ", id],
            )
            .unwrap();
        }
        // Whitespace-only storage compares as the empty list.
        assert!(mgr.set_meeting_summary(id, &[], &[section("t", "c")]).unwrap());
    }

    /// Summary CAS (FR-3): unknown meeting ids are an explicit error,
    /// never a silent no-op.
    #[test]
    fn summary_cas_unknown_id_is_error() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        assert!(mgr.set_meeting_summary(999, &[], &[section("t", "c")]).is_err());
    }

    /// The remaining Granola columns round-trip through the typed structs and
    /// corrupted JSON degrades to `None` instead of failing the read (FR-4);
    /// action items now live in `tasks` and read back through
    /// `resolved_tasks` (stage C).
    #[test]
    fn granola_columns_roundtrip_and_degrade_on_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let task_id = {
            let conn = mgr.conn();
            conn.execute(
                "UPDATE meetings SET enhanced_summary = ?1, calendar_event_id = ?2
                 WHERE id = ?3",
                rusqlite::params![
                    r#"[{"title":"Decisions","content":"Ship v2"}]"#,
                    "cal-123",
                    id,
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_text, status, position)
                 VALUES (?1, 'k0', 'send recap', 'Alice', 'open', 0)",
                [id],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(
            detail.enhanced_summary,
            Some(vec![SummarySection {
                title: "Decisions".into(),
                content: "Ship v2".into(),
            }]),
        );
        assert_eq!(
            detail.action_items,
            Some(vec![ActionItem {
                id: task_id,
                task: "send recap".into(),
                assignee: Some("Alice".into()),
                status: ActionItemStatus::Open,
            }]),
        );
        assert_eq!(detail.calendar_event_id.as_deref(), Some("cal-123"));
        assert_eq!(detail.folder_id, None);

        {
            let conn = mgr.conn();
            conn.execute(
                "UPDATE meetings SET enhanced_summary = '{not json' WHERE id = ?1",
                [id],
            )
            .unwrap();
        }
        let detail = mgr.get_meeting(id).unwrap().unwrap();
        assert_eq!(detail.enhanced_summary, None, "corrupt JSON must degrade");
        // The action item survives the unrelated corruption and still reads.
        assert_eq!(
            detail.action_items.as_deref().map(|v| v.len()),
            Some(1),
            "action items must still read after summary corruption",
        );
    }

    /// The `entities` table enforces its CHECK/UNIQUE constraints and a
    /// deleted folder nulls `meetings.folder_id` without cascading (FR-3).
    #[test]
    fn folder_delete_sets_meeting_folder_id_null() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let (folder_id, meeting_id) = {
            let conn = mgr.conn();
            conn.execute("INSERT INTO entities (entity_type, name) VALUES ('folder', 'Work')", [])
                .unwrap();
            let folder_id = conn.last_insert_rowid();
            conn.execute(
                "UPDATE meetings SET folder_id = ?1 WHERE id = ?2",
                rusqlite::params![folder_id, id],
            )
            .unwrap();
            (folder_id, id)
        };
        {
            let conn = mgr.conn();
            // CHECK constraint rejects unknown entity types.
            assert!(
                conn.execute("INSERT INTO entities (entity_type, name) VALUES ('team', 'X')", [])
                    .is_err()
            );
            // UNIQUE(entity_type, name) rejects duplicates.
            assert!(
                conn.execute(
                    "INSERT INTO entities (entity_type, name) VALUES ('folder', 'Work')",
                    []
                )
                .is_err()
            );
            conn.execute("DELETE FROM entities WHERE id = ?1", [folder_id])
                .unwrap();
            let fid: Option<i64> = conn
                .query_row(
                    "SELECT folder_id FROM meetings WHERE id = ?1",
                    [meeting_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(fid, None, "folder deletion must null the reference");
        }
        // The meeting itself survives (ON DELETE SET NULL, not CASCADE).
        assert!(mgr.get_meeting(meeting_id).unwrap().is_some());
    }

    /// A recording row whose file the test writes itself, so the accessors are
    /// exercised without a real encoder.
    fn write_recording(mgr: &StorageManager, meeting_id: i64, created_at: i64) -> PathBuf {
        std::fs::create_dir_all(mgr.audio_dir()).unwrap();
        let path = mgr.audio_dir().join(format!("meeting-{meeting_id}.flac"));
        std::fs::write(&path, b"fLaC").unwrap();
        mgr.save_audio(&AudioRecording {
            meeting_id,
            path: path.to_string_lossy().into_owned(),
            codec: "flac".to_string(),
            sample_rate: 16_000,
            channels: 1,
            duration_ms: 1_000,
            bytes: 4,
            created_at,
        })
        .unwrap();
        path
    }

    #[test]
    fn delete_meeting_removes_the_audio_row_and_file() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (meeting, segment) = {
            let conn = mgr.conn();
            let meeting = insert_meeting(&conn, "meeting");
            let segment = insert_segment(&conn, meeting, unknown, "hello world");
            (meeting, segment)
        };
        mgr.set_segment_highlight(segment, true, 1).unwrap();
        let path = write_recording(&mgr, meeting, 1);

        mgr.delete_meeting(meeting).unwrap();

        assert!(!path.exists(), "the recording file must go with its meeting");
        assert!(mgr.get_audio(meeting).unwrap().is_none());
        let conn = mgr.conn();
        let segments: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |row| row.get(0))
            .unwrap();
        let highlights: i64 = conn
            .query_row("SELECT count(*) FROM segment_highlights", [], |row| row.get(0))
            .unwrap();
        assert_eq!((segments, highlights), (0, 0));
    }

    #[test]
    fn deleting_audio_alone_keeps_the_meeting_segments_and_highlights() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (meeting, segment) = {
            let conn = mgr.conn();
            let meeting = insert_meeting(&conn, "meeting");
            let segment = insert_segment(&conn, meeting, unknown, "hello world");
            (meeting, segment)
        };
        mgr.set_segment_highlight(segment, true, 1).unwrap();
        let path = write_recording(&mgr, meeting, 1);

        mgr.delete_audio(meeting).unwrap();

        assert!(!path.exists(), "the recording file must be removed");
        assert!(mgr.get_audio(meeting).unwrap().is_none());
        // Deleting the recording never touches the record it belongs to.
        let detail = mgr.get_meeting(meeting).unwrap().expect("meeting kept");
        assert_eq!(detail.segments.len(), 1);
        assert!(detail.segments[0].highlighted);
        assert!(detail.audio.is_none());
    }

    #[test]
    fn segment_highlights_round_trip_with_the_detail() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (marked, plain) = {
            let conn = mgr.conn();
            let meeting = insert_meeting(&conn, "meeting");
            (
                insert_segment(&conn, meeting, unknown, "keep this"),
                insert_segment(&conn, meeting, unknown, "not this"),
            )
        };
        mgr.set_segment_highlight(marked, true, 7).unwrap();
        // Idempotent on re-mark, no-op unmark of an unmarked line.
        mgr.set_segment_highlight(marked, true, 8).unwrap();
        mgr.set_segment_highlight(plain, false, 8).unwrap();

        let detail = mgr.get_meeting(1).unwrap().unwrap();
        let flags: Vec<bool> = detail.segments.iter().map(|s| s.highlighted).collect();
        assert_eq!(flags, vec![true, false]);

        mgr.set_segment_highlight(marked, false, 9).unwrap();
        let detail = mgr.get_meeting(1).unwrap().unwrap();
        assert!(detail.segments.iter().all(|s| !s.highlighted));
    }

    #[test]
    fn retention_prunes_the_recording_but_keeps_the_meeting() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (old, recent) = {
            let conn = mgr.conn();
            let old = insert_meeting(&conn, "meeting");
            let recent = insert_meeting(&conn, "meeting");
            insert_segment(&conn, old, unknown, "old line");
            insert_segment(&conn, recent, unknown, "recent line");
            (old, recent)
        };
        let old_path = write_recording(&mgr, old, 100);
        let recent_path = write_recording(&mgr, recent, 1_000);

        let pruned = mgr.prune_audio_before(500).unwrap();

        assert_eq!(pruned, 1);
        assert!(!old_path.exists(), "the expired recording must be pruned");
        assert!(recent_path.exists(), "a recording inside the window stays");
        assert!(mgr.get_audio(old).unwrap().is_none());
        assert!(mgr.get_audio(recent).unwrap().is_some());
        // Pruning never removes a meeting or its transcript.
        let detail = mgr.get_meeting(old).unwrap().expect("meeting kept");
        assert_eq!(detail.segments.len(), 1);
        assert!(detail.audio.is_none());
    }

    #[test]
    fn a_missing_recording_file_reports_no_audio() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };
        write_recording(&mgr, meeting, 1);
        std::fs::remove_file(mgr.audio_dir().join(format!("meeting-{meeting}.flac"))).unwrap();

        assert!(mgr.get_audio(meeting).unwrap().is_none());
        assert!(mgr.get_meeting(meeting).unwrap().unwrap().audio.is_none());
    }
}
