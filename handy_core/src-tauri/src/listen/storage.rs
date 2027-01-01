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
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use specta::Type;
use tauri::AppHandle;

use super::migrations;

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

/// How many hits of one kind (transcript lines / summary sections / action
/// items) one meeting returns, so a common word cannot flood the result list.
const SEARCH_HITS_PER_KIND: usize = 3;

/// The schema `listen.db` is built from (D2/D10). A fresh database is
/// created from this baseline in one transaction and stamped with the
/// latest `user_version`; older databases are upgraded version by version
/// (see [`migrations`]). The baseline must describe exactly the schema the
/// migration chain ends at — the equivalence test in [`migrations`] locks
/// every object, column, constraint and index against the migrated shape.
/// Every object is created with `IF NOT EXISTS` so the baseline also
/// tolerates partially created databases.
pub(crate) const BASELINE_SCHEMA_SQL: &str = r#"
-- folders (projects) only; the person/company entity types are legacy.
CREATE TABLE IF NOT EXISTS entities (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type TEXT NOT NULL CHECK (entity_type IN ('folder', 'person', 'company')),
    name TEXT NOT NULL,
    metadata TEXT,
    UNIQUE (entity_type, name)
);

-- devices: installs that have written to this database. Empty on a fresh
-- database; the current install registers itself at startup.
CREATE TABLE IF NOT EXISTS devices (
    device_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    last_seen INTEGER NOT NULL
);

-- meetings: stable identity (uuid), revision tracking (sync_version /
-- dirty / remote_version), device provenance, lifecycle and pipeline
-- state. `deleted_at` marks a tombstoned meeting that every query hides.
CREATE TABLE IF NOT EXISTS meetings (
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

-- people: one row per real person. `kind` tells a real person from a shared
-- account (a meeting-room device or a dial-in line whose mic is open behind
-- several people); `is_self` marks the local user, at most one row;
-- `is_system` marks the reserved unknown-speaker row, at most one row, so its
-- identity never depends on its display name. Display names may repeat: two
-- real people can share a name, and the local `id` keeps them apart.
CREATE TABLE IF NOT EXISTS people (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'person' CHECK (kind IN ('person', 'shared')),
    is_self INTEGER NOT NULL DEFAULT 0 CHECK (is_self IN (0, 1)),
    is_system INTEGER NOT NULL DEFAULT 0 CHECK (is_system IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_people_self ON people(is_self) WHERE is_self = 1;
CREATE UNIQUE INDEX IF NOT EXISTS idx_people_system ON people(is_system) WHERE is_system = 1;

-- voice_profile_prototypes: a small gallery of voiceprints per person and
-- embedding model, so one person's voice stays matchable across devices and
-- occasions whose voiceprints differ. Each row is a unit-normalized f32
-- little-endian centroid of acoustically similar clusters; `weight` is the
-- accumulated confirmed quality weight (capped at 50) and 0 marks an
-- unconfirmed guess seed. A person holds at most 4 prototypes: a new condition
-- starts its own instead of blurring the others. Shared accounts
-- (`kind = 'shared'`) have no single voice and are never enrolled. On-device
-- only, never audio.
CREATE TABLE IF NOT EXISTS voice_profile_prototypes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    person_id INTEGER NOT NULL REFERENCES people(id) ON DELETE CASCADE,
    model_id TEXT NOT NULL,
    centroid BLOB NOT NULL,
    weight INTEGER NOT NULL CHECK (weight >= 0),
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_voice_profile_prototypes_person
    ON voice_profile_prototypes(person_id, model_id);

CREATE TABLE IF NOT EXISTS segments (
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
    is_self INTEGER NOT NULL DEFAULT 0,
    uuid TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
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

-- companies: one row per non-public email domain seen across people's emails.
-- Identity is the canonical domain; `name` and `notes` are the only user edits
-- and survive identifier churn (a company is never garbage-collected). Every
-- membership (people, meetings, open items) is derived, so nothing else is
-- stored here.
CREATE TABLE IF NOT EXISTS companies (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uuid TEXT NOT NULL UNIQUE,
    domain TEXT NOT NULL UNIQUE COLLATE NOCASE,
    name TEXT NOT NULL,
    notes TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

-- meeting_participants: everyone in the meeting, including silently present
-- attendees who never had a mic open.
CREATE TABLE IF NOT EXISTS meeting_participants (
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
CREATE INDEX IF NOT EXISTS idx_meeting_participants_person ON meeting_participants(person_id);

-- tasks: action items, one assignee per row; replaces the old meetings.action_items
-- JSON column (D6). A row points either at a person (assignee_id / requester_id) or
-- at a voice cluster of this meeting (assignee_cluster_key / requester_cluster_key),
-- keeping the raw assignee text as a last-resort label.
CREATE TABLE IF NOT EXISTS tasks (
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
CREATE INDEX IF NOT EXISTS idx_tasks_assignee ON tasks(assignee_id, status);
CREATE INDEX IF NOT EXISTS idx_tasks_requester ON tasks(requester_id, status);

-- resolved_tasks: read every task with its display names resolved. The assignee
-- follows the cluster it points at, redirecting through `merged_into`, so a task
-- keeps up when the speaker is later named or merged without any rewrite.
CREATE VIEW IF NOT EXISTS resolved_tasks AS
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

-- listen_audio: the recorded audio of one meeting, at most one row per meeting
-- (D4). Deleting the meeting cascades to this row; the audio file on disk is
-- removed by the storage layer, which owns the recording directory.
CREATE TABLE IF NOT EXISTS listen_audio (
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

-- segment_highlights: user-marked key lines (D7). One row per marked segment;
-- deleting the segment or its meeting clears the mark.
CREATE TABLE IF NOT EXISTS segment_highlights (
    segment_id INTEGER PRIMARY KEY REFERENCES segments(id) ON DELETE CASCADE,
    uuid TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

-- meeting_files: the logical file manifest, one row per file the meeting
-- owns regardless of whether a local copy is cached on this device.
CREATE TABLE IF NOT EXISTS meeting_files (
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
CREATE TABLE IF NOT EXISTS pending_file_deletions (
    meeting_uuid TEXT NOT NULL,
    revision INTEGER NOT NULL,
    relative_path TEXT NOT NULL,
    PRIMARY KEY (meeting_uuid, revision, relative_path)
);

-- agent_sessions: one conversation of the Agent Chat module (add-listen-agent-chat D5).
-- `cwd` is the folder every turn of the conversation runs in; `last_agent`
-- is the agent that ran or was picked last; `unread` marks a finished turn
-- the user has not looked at yet.
CREATE TABLE IF NOT EXISTS agent_sessions (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    cwd TEXT NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_agent TEXT NOT NULL,
    unread INTEGER NOT NULL DEFAULT 0 CHECK (unread IN (0, 1))
);

-- agent_session_agents: latest native session handle per conversation and
-- agent, so switching back can resume the agent's own session (D6).
CREATE TABLE IF NOT EXISTS agent_session_agents (
    session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    agent TEXT NOT NULL,
    transport TEXT NOT NULL,
    native_id TEXT,
    resume_cursor TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (session_id, agent)
);

-- agent_messages: ordered messages of a conversation. `blocks_json` holds the
-- typed block array (text, tool call, permission, error, notice, switch);
-- `seq` orders messages within a conversation.
CREATE TABLE IF NOT EXISTS agent_messages (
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
CREATE INDEX IF NOT EXISTS idx_agent_messages_session_seq
    ON agent_messages(session_id, seq);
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
    /// The Space the meeting is filed in, or `None` for "My Notes" (the
    /// unfiled default). Carried on the list row so the UI can filter by
    /// Space without a second lookup.
    pub folder_id: Option<i64>,
}

/// Where one search hit lives inside a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum SearchHitKind {
    Transcript,
    Summary,
    Note,
    Todo,
}

/// One matching place inside a meeting: a short excerpt for the result list
/// plus the ids needed to jump to the exact line or item.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct SearchHit {
    pub kind: SearchHitKind,
    pub snippet: String,
    /// Summary section the excerpt came from (AI summary hits only).
    pub section_title: Option<String>,
    /// Transcript segment the hit belongs to (transcript hits only).
    pub segment_id: Option<i64>,
    /// Action item the hit belongs to (todo hits only).
    pub task_id: Option<i64>,
    /// Segment start time in ms (transcript hits only).
    pub start_ms: Option<i64>,
}

/// One meeting's search result: its list row plus every matching place, in
/// transcript / summary / note / todo order.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct MeetingSearchResult {
    pub meeting: MeetingSummary,
    pub hits: Vec<SearchHit>,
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
    pub companies: Vec<CompanyRef>,
    pub meetings: Vec<MeetingSummary>,
    pub tasks: Vec<TaskDebt>,
    pub cooccurrences: Vec<PersonCooccurrence>,
}

/// A company as seen from a person: the display name and the domain it is keyed
/// by (the domain is what links the two, and never changes).
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct CompanyRef {
    pub name: String,
    pub domain: String,
}

/// One row of the company directory: the stable id, the canonical domain and the
/// editable display name.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct CompanySummary {
    pub id: i64,
    pub domain: String,
    pub name: String,
}

/// One person linked to a company, derived from their email domain.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct CompanyPerson {
    pub id: i64,
    pub name: String,
}

/// Everything the company view shows for one company (D5/D6): the editable
/// name/notes plus the derived people, meetings and open action items.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct CompanyDetail {
    pub id: i64,
    pub domain: String,
    pub name: String,
    pub notes: Option<String>,
    pub people: Vec<CompanyPerson>,
    pub meetings: Vec<MeetingSummary>,
    pub tasks: Vec<TaskDebt>,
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

/// A named Space (a project or subject several meetings belong to), stored as
/// an `entities(entity_type='folder')` row. The built-in "My Notes" is not a
/// row at all: it is the absence of a Space (`meetings.folder_id IS NULL`), so
/// it can never be renamed or deleted.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
pub struct Space {
    pub id: i64,
    pub name: String,
}

/// Stop the app from opening a `listen.db` built before display names could
/// repeat (design: clean upgrade, no in-place migration). The pre-change
/// `people` table enforced `UNIQUE(name)`, which the baseline schema no longer
/// adds and `CREATE TABLE IF NOT EXISTS` cannot drop; opening it would make a
/// second person with the same name fail at runtime. The `is_system` column is
/// the marker of the new table, so an existing one without it predates this
/// change and the user must reset or back it up.
fn reject_incompatible_schema(conn: &Connection) -> Result<()> {
    let has_people: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'people')",
        [],
        |row| row.get(0),
    )?;
    if !has_people {
        return Ok(());
    }
    let has_is_system = conn
        .prepare("SELECT 1 FROM pragma_table_info('people') WHERE name = 'is_system'")?
        .exists([])?;
    anyhow::ensure!(
        has_is_system,
        "this listen.db was created before duplicate names were allowed. Back up or delete \
         listen.db and the listen_audio directory, then restart to begin with an empty database."
    );
    Ok(())
}

/// The install-private device configuration file, kept beside `listen.db`
/// rather than inside it (design: install-private config stays separate
/// from copyable meeting data).
/// Copying the database to another install must not carry this install's
/// identity along, so the id lives in its own file and is registered into
/// the `devices` table at startup instead of being read back from it.
const DEVICE_FILE: &str = "device.json";

#[derive(Serialize, Deserialize)]
struct DeviceConfig {
    device_id: String,
}

/// Load this install's device id from its private config file, generating
/// and persisting a fresh one on first launch.
fn load_or_create_device_id(data_dir: &Path) -> Result<String> {
    let path = data_dir.join(DEVICE_FILE);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let config: DeviceConfig =
            serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
        anyhow::ensure!(
            !config.device_id.trim().is_empty(),
            "{} holds no device id",
            path.display()
        );
        return Ok(config.device_id);
    }
    let config = DeviceConfig {
        device_id: uuid::Uuid::new_v4().to_string(),
    };
    // Write through a temp file and rename so a crash mid-write can never
    // leave a half-written config that would fail to parse on the next
    // launch (design: atomic generation on first launch).
    let tmp = data_dir.join(format!("{DEVICE_FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_string(&config).context("encode device config")?)
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("create {}", path.display()))?;
    Ok(config.device_id)
}

/// Register this install in the `devices` table: insert the row once, then
/// only refresh `last_seen` on later starts (design: registered at startup).
/// Rows for other installs are history and are never touched: the current
/// device comes from the config file, never guessed from this table.
fn register_device(conn: &Connection, device_id: &str) -> Result<()> {
    let name = tauri_plugin_os::hostname();
    conn.execute(
        "INSERT INTO devices (device_id, name, last_seen) VALUES (?1, ?2, ?3)
         ON CONFLICT(device_id) DO UPDATE SET last_seen = excluded.last_seen",
        params![device_id, name, migrations::now_ms()],
    )
    .context("register device")?;
    Ok(())
}

pub struct StorageManager {
    conn: Mutex<Connection>,
    /// Directory of the recorded audio files (D4): next to `listen.db`, so a
    /// test's tempdir keeps both together. The storage layer owns it because
    /// it also removes the files when a recording is deleted or pruned.
    audio_dir: PathBuf,
    /// This install's stable identity (design: device ownership). Kept
    /// outside the
    /// database; new rows are stamped with it as their provenance.
    #[allow(dead_code)] // consumed by provenance writes (tasks 2.x)
    device_id: String,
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
        // Stop on a database from before display names were allowed to repeat
        // instead of opening it under the old `UNIQUE(name)` rule.
        reject_incompatible_schema(&conn)?;
        // Versioned schema (add-sync-ready-data-model): a fresh file is
        // initialized at the latest baseline in one transaction; an existing
        // one is upgraded version by version and never re-baselined.
        let data_dir = db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        migrations::run(&conn, &data_dir)?;
        // Register this install once the schema is current (design:
        // registered at startup). The identity itself comes from the private
        // config file,
        // never from the devices table.
        let device_id = load_or_create_device_id(&data_dir)?;
        register_device(&conn, &device_id)?;
        let unknown_speaker_id = ensure_unknown_speaker(&conn)?;
        let audio_dir = data_dir.join("listen_audio");
        let store = Self {
            conn: Mutex::new(conn),
            audio_dir,
            device_id,
            unknown_speaker_id,
        };
        // This install's rows left active by a dead process are reclaimed
        // once the device identity is known; other devices' rows are kept.
        store.recover_interrupted_sessions()?;
        Ok(store)
    }

    /// Directory the session recorder writes a meeting's audio into.
    pub fn audio_dir(&self) -> &Path {
        &self.audio_dir
    }

    /// Stable uuid of a meeting by row id, used to derive file names that
    /// survive sync (`meeting-{uuid}.flac`, `attachments/{meeting_uuid}/`).
    /// Returns `None` for a missing meeting.
    pub fn meeting_uuid(&self, meeting_id: i64) -> Result<Option<String>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare("SELECT uuid FROM meetings WHERE id = ?1")?;
        let mut rows = stmt.query(rusqlite::params![meeting_id])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }

    /// A recording reference relative to the data root (`listen_audio/<name>`),
    /// the same convention as attachment references. A recording outside the
    /// data root is refused: the manifest must stay portable across roots.
    fn relative_recording_path(&self, path: &str) -> Result<String> {
        let data_dir = self.audio_dir.parent().unwrap_or_else(|| Path::new(""));
        let relative = Path::new(path)
            .strip_prefix(data_dir)
            .map_err(|_| anyhow::anyhow!("recording {path} lives outside the data dir"))?
            .to_string_lossy()
            .replace('\\', "/");
        Ok(relative)
    }

    /// This install's device id (design: device ownership). Lives in the
    /// private
    /// config file, so a copied database never carries it along.
    #[allow(dead_code)] // consumed by provenance writes (tasks 2.x)
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Id of the Unknown Speaker row (P4); segments re-point here when
    /// their speaker is deleted.
    pub fn unknown_speaker_id(&self) -> i64 {
        self.unknown_speaker_id
    }

    /// Get or create a local speaker row by display name and return its id.
    /// Used at session teardown to map UIA speaker names (trusted verbatim,
    /// FR-4) onto the speakers table. A name several people share is left
    /// unresolved: the zero/one/many rule returns the Unknown Speaker id rather
    /// than guess or create a third person (design).
    pub fn ensure_speaker(&self, name: &str) -> Result<i64> {
        let conn = self.lock_conn();
        match naming::resolve_name(&conn, name)? {
            naming::NameMatch::One(id) => Ok(id),
            naming::NameMatch::None => naming::create_person(&conn, name),
            naming::NameMatch::Many(_) => Ok(self.unknown_speaker_id),
        }
    }

    /// Create a new person with this display name (the People directory's
    /// explicit creation path). Unlike `ensure_speaker` it never reuses an
    /// existing row: a second person with an existing name is allowed (design),
    /// and the UI confirms that choice. Returns the new person's id.
    pub fn create_speaker(&self, name: &str) -> Result<i64> {
        anyhow::ensure!(!name.trim().is_empty(), "choose a person's name");
        let conn = self.lock_conn();
        naming::create_person(&conn, name)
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
        let now = migrations::now_ms();
        // A saved meeting is a finished one by definition: it lands as
        // `ended` with this install as origin and recording device.
        tx.execute(
            "INSERT INTO meetings (mode, title, started_at, ended_at, uuid, created_at,
                updated_at, origin_device_id, recording_device_id, lifecycle)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?7, 'ended')",
            rusqlite::params![
                mode,
                title,
                started_at,
                ended_at,
                uuid::Uuid::new_v4().to_string(),
                now,
                self.device_id,
            ],
        )?;
        let meeting_id = tx.last_insert_rowid();
        {
            let mut stmt = tx.prepare(
                "INSERT INTO segments
                    (uuid, meeting_id, speaker_id, speaker_label, start_ms, end_ms, text,
                     chapter_title, is_overlapping, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            )?;
            for segment in segments {
                stmt.execute(rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    meeting_id,
                    segment.speaker_id,
                    None::<String>, // legacy speaker_label column
                    segment.start_ms,
                    segment.end_ms,
                    segment.text,
                    segment.chapter_title,
                    segment.is_overlapping,
                    now,
                ])?;
            }
        }
        tx.commit()?;
        Ok(meeting_id)
    }

    /// Insert the active row of a session that just started successfully:
    /// lifecycle `recording` on this device, `ended_at` stays NULL until
    /// `complete_meeting` finishes it, so the MCP server can find the
    /// meeting in progress (FR-1, task 1.1; design: a locally started
    /// recording is marked `recording`, and the new row is stamped with its
    /// origin and recording device).
    pub fn create_active_meeting(&self, mode: &str, title: &str, started_at: i64) -> Result<i64> {
        let conn = self.lock_conn();
        let now = migrations::now_ms();
        conn.execute(
            "INSERT INTO meetings (mode, title, started_at, ended_at, uuid, created_at,
                updated_at, origin_device_id, recording_device_id, lifecycle)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?5, ?6, ?6, 'recording')",
            rusqlite::params![
                mode,
                title,
                started_at,
                uuid::Uuid::new_v4().to_string(),
                now,
                self.device_id,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Append one finalized segment to an active meeting (task 1.1) and
    /// return its row id (used by the live collector to merge same-speaker
    /// continuations into this row later). The mapping that produced the
    /// `SegmentInput` is shared with stop-time retries (session.rs) so
    /// incremental and final writes cannot diverge.
    pub fn append_meeting_segment(&self, meeting_id: i64, segment: &SegmentInput) -> Result<i64> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting_id)?;
            let now = migrations::now_ms();
            tx.execute(
                "INSERT INTO segments
                    (uuid, meeting_id, speaker_id, speaker_label, start_ms, end_ms, text,
                     chapter_title, is_overlapping, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    meeting_id,
                    segment.speaker_id,
                    None::<String>, // legacy speaker_label column
                    segment.start_ms,
                    segment.end_ms,
                    segment.text,
                    segment.chapter_title,
                    segment.is_overlapping,
                    now,
                ],
            )?;
            let row_id = tx.last_insert_rowid();
            bump_meeting_revision(tx, meeting_id)?;
            Ok(row_id)
        })
    }

    /// Merge a same-speaker continuation into an existing row: the row takes
    /// the caller's already-joined `merged_text` (the caller owns the
    /// script-aware separator) and its `end_ms` is extended to the
    /// continuation's end. The FTS index follows through the
    /// `segments_fts_update` trigger (NFR-4).
    pub fn merge_meeting_segment(&self, row_id: i64, merged_text: &str, end_ms: i64) -> Result<()> {
        self.transaction(|tx| {
            let meeting_id: i64 = tx
                .query_row("SELECT meeting_id FROM segments WHERE id = ?1", [row_id], |row| {
                    row.get(0)
                })
                .context("segment {row_id} not found")?;
            ensure_live_meeting(tx, meeting_id)?;
            tx.execute(
                "UPDATE segments SET text = ?2, end_ms = ?3, updated_at = ?4 WHERE id = ?1",
                rusqlite::params![row_id, merged_text, end_ms, migrations::now_ms()],
            )?;
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
    }

    /// Conditionally replace one segment's text with a committed correction
    /// (design decision 2). The single UPDATE is atomic: it succeeds only
    /// while the meeting and row still exist, the meeting is not deleted,
    /// and the row text still equals the sealed snapshot's text, so a result
    /// that raced a user edit, a merge, a re-split or a delete is discarded
    /// instead of overwriting newer state. Speaker attribution and wall-clock
    /// spans are deliberately NOT matched: the voice pipeline legitimately
    /// rewrites them while a correction is in flight (late labels re-
    /// attribute provisional rows, cluster merges rename speakers), and a
    /// correction whose baseline text is still current must land anyway.
    /// A landed correction bumps the meeting's sync revision like any other
    /// content write, and the FTS index follows through the
    /// `segments_fts_update` trigger (NFR-4). Returns whether the correction
    /// landed.
    pub fn apply_meeting_segment_correction(
        &self,
        meeting_id: i64,
        row_id: i64,
        expected_text: &str,
        corrected_text: &str,
    ) -> Result<bool> {
        self.transaction(|tx| {
            let updated = tx.execute(
                "UPDATE segments SET text = ?4, updated_at = ?5
                 WHERE id = ?2 AND meeting_id = ?1 AND text = ?3
                   AND EXISTS (SELECT 1 FROM meetings WHERE id = ?1 AND deleted_at IS NULL)",
                rusqlite::params![
                    meeting_id,
                    row_id,
                    expected_text,
                    corrected_text,
                    migrations::now_ms(),
                ],
            )?;
            if updated == 1 {
                bump_meeting_revision(tx, meeting_id)?;
            }
            Ok(updated == 1)
        })
    }

    /// Mark a meeting finished once every accepted segment is persisted
    /// (task 1.1): lifecycle drops to `ended` (design: normal completion
    /// marks `ended`).
    /// The row must exist; completing an unknown id is an error instead of
    /// a silent no-op.
    pub fn complete_meeting(&self, meeting_id: i64, ended_at: i64) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET ended_at = ?1, lifecycle = 'ended', updated_at = ?2
             WHERE id = ?3 AND deleted_at IS NULL",
            rusqlite::params![ended_at, migrations::now_ms(), meeting_id],
        )?;
        if updated == 0 {
            // Distinguish an unknown id from a tombstoned one.
            ensure_live_meeting(&conn, meeting_id)?;
        }
        Ok(())
    }

    /// Mark that the meeting has usable audio waiting to be transcribed
    /// (design: usable audio waiting for processing is `audio_ready`). The
    /// caller stores the
    /// audio first; the row must exist.
    pub fn mark_audio_ready(&self, meeting_id: i64) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET pipeline_state = 'audio_ready', updated_at = ?2
             WHERE id = ?1 AND deleted_at IS NULL",
            rusqlite::params![meeting_id, migrations::now_ms()],
        )?;
        if updated == 0 {
            ensure_live_meeting(&conn, meeting_id)?;
        }
        Ok(())
    }

    /// Claim transcription for a device (design: claiming marks
    /// `transcribing`, and transcribing must carry the responsible device).
    /// The CHECK constraint rejects a NULL device at the DB layer as well.
    pub fn start_transcription(&self, meeting_id: i64, transcription_device_id: &str) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET pipeline_state = 'transcribing',
                transcription_device_id = ?2, updated_at = ?3
             WHERE id = ?1 AND deleted_at IS NULL",
            rusqlite::params![meeting_id, transcription_device_id, migrations::now_ms()],
        )?;
        if updated == 0 {
            ensure_live_meeting(&conn, meeting_id)?;
        }
        Ok(())
    }

    /// Mark transcription confirmed done (design: confirmed completion with
    /// transcript rows is `transcribed`). A meeting without any transcript
    /// rows cannot pass — partial results must not impersonate completion
    /// (spec: partial results must not impersonate completion).
    pub fn mark_transcribed(&self, meeting_id: i64, transcription_device_id: &str) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET pipeline_state = 'transcribed',
                transcription_device_id = ?2, updated_at = ?3
             WHERE id = ?1 AND deleted_at IS NULL
               AND EXISTS (SELECT 1 FROM segments WHERE meeting_id = meetings.id)",
            rusqlite::params![meeting_id, transcription_device_id, migrations::now_ms()],
        )?;
        if updated == 0 {
            // Not-found and tombstoned take priority over the no-transcript
            // error; both are impossible to confuse under the connection lock.
            ensure_live_meeting(&conn, meeting_id)?;
            anyhow::bail!("meeting {meeting_id} has no transcript to mark transcribed");
        }
        Ok(())
    }

    /// Transcription failed: fall back to `audio_ready` when retryable
    /// audio exists, otherwise `none` (spec: a failure falls back to
    /// `audio_ready` when retryable audio exists, else `none`). Partial
    /// segments are kept, not dropped.
    pub fn mark_transcription_failed(&self, meeting_id: i64) -> Result<()> {
        let conn = self.lock_conn();
        let updated = conn.execute(
            "UPDATE meetings SET pipeline_state =
                CASE WHEN EXISTS (SELECT 1 FROM listen_audio WHERE meeting_id = meetings.id)
                     THEN 'audio_ready' ELSE 'none' END,
                updated_at = ?2
             WHERE id = ?1 AND deleted_at IS NULL",
            rusqlite::params![meeting_id, migrations::now_ms()],
        )?;
        if updated == 0 {
            ensure_live_meeting(&conn, meeting_id)?;
        }
        Ok(())
    }

    /// Reclaim rows this device left active when the previous process died
    /// (design: on restart reclaim only this device's dead sessions, keep
    /// partial results, and fall back by available audio). Runs once at open
    /// before any session can exist, so
    /// every still-active row of this install is stale by definition; rows
    /// belonging to other devices are never touched.
    pub fn recover_interrupted_sessions(&self) -> Result<()> {
        let conn = self.lock_conn();
        let now = migrations::now_ms();
        conn.execute(
            "UPDATE meetings SET lifecycle = 'ended', updated_at = ?1
             WHERE lifecycle = 'recording' AND origin_device_id = ?2
               AND deleted_at IS NULL",
            rusqlite::params![now, self.device_id],
        )?;
        conn.execute(
            "UPDATE meetings SET pipeline_state =
                CASE WHEN EXISTS (SELECT 1 FROM listen_audio WHERE meeting_id = meetings.id)
                     THEN 'audio_ready' ELSE 'none' END,
                updated_at = ?1
             WHERE pipeline_state = 'transcribing' AND transcription_device_id = ?2
               AND deleted_at IS NULL",
            rusqlite::params![now, self.device_id],
        )?;
        Ok(())
    }

    /// Rename one meeting (task 2.1). The caller owns normalization; the row
    /// must exist, so renaming an unknown id is an error instead of a silent
    /// no-op (matching `complete_meeting`). Writing the same title again
    /// leaves the revision untouched.
    pub fn set_meeting_title(&self, meeting_id: i64, title: &str) -> Result<()> {
        self.transaction(|tx| {
            // `title IS NOT ?2` keeps a same-value rewrite from bumping the
            // revision; SQL NULL never compares equal, so clearing with NULL
            // still counts as a change.
            let changed = tx.execute(
                "UPDATE meetings SET title = ?2
                 WHERE id = ?1 AND title IS NOT ?2 AND deleted_at IS NULL",
                rusqlite::params![meeting_id, title],
            )?;
            if changed == 0 {
                // Same title is fine as long as the row is alive; not-found
                // and tombstoned stay explicit errors.
                ensure_live_meeting(tx, meeting_id)?;
                return Ok(());
            }
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
    }

    /// All finished sessions, newest first (FR-11 list view).
    pub fn list_meetings(&self) -> Result<Vec<MeetingSummary>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                    (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id),
                    m.folder_id
             FROM meetings m
             WHERE m.deleted_at IS NULL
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
             FROM meetings WHERE id = ?1 AND deleted_at IS NULL",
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
            audio: load_audio(&conn, id, self.audio_dir())?,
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
        // Tombstoned meetings read as empty history (task 4.2).
        if !is_live_meeting(&conn, id)? {
            return Ok(Vec::new());
        }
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
        self.transaction(|tx| {
            // A same-value rewrite leaves the revision untouched; the IS NOT
            // comparison treats stored NULL vs `None` as unchanged too.
            let changed = tx.execute(
                "UPDATE meetings SET user_scratchpad = ?1
                 WHERE id = ?2 AND user_scratchpad IS NOT ?1 AND deleted_at IS NULL",
                rusqlite::params![scratchpad, meeting_id],
            )?;
            if changed == 0 {
                ensure_live_meeting(tx, meeting_id)?;
                return Ok(());
            }
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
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
        let (raw, deleted): (Option<String>, bool) = tx
            .query_row(
                "SELECT enhanced_summary, deleted_at IS NOT NULL FROM meetings WHERE id = ?1",
                [meeting_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow::anyhow!("meeting {meeting_id} not found"))?;
        // A late summary write to a tombstoned meeting fails without
        // touching the row (spec: a late write to a tombstoned meeting fails).
        anyhow::ensure!(!deleted, "meeting {meeting_id} is deleted");
        // NULL and empty strings compare as the empty list; corrupted JSON
        // parses to `None`, which never equals any base.
        let stored: Option<Vec<SummarySection>> = match &raw {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).ok(),
            _ => Some(Vec::new()),
        };
        if !stored.as_deref().is_some_and(|stored| stored == base) {
            return Ok(false);
        }
        // Saving identical sections writes nothing and does not bump the
        // revision (spec: no change writes nothing).
        if sections == base {
            return Ok(false);
        }
        let value =
            if sections.is_empty() { None } else { Some(serde_json::to_string(sections)?) };
        tx.execute(
            "UPDATE meetings SET enhanced_summary = ?1 WHERE id = ?2",
            rusqlite::params![value, meeting_id],
        )?;
        bump_meeting_revision(&tx, meeting_id)?;
        tx.commit()?;
        Ok(true)
    }

    /// Toggle one action item's completion (FR-9/D6). The `tasks` table is
    /// co-owned by MCP agents and the app; the app only flips `status` and
    /// leaves the row identity alone, so a later MCP rewrite still matches it
    /// by `item_key` and keeps the change. Unknown task ids are an explicit
    /// error, never a silent no-op.
    pub fn set_task_status(&self, task_id: i64, done: bool) -> Result<()> {
        self.transaction(|tx| {
            let meeting_id: i64 = tx
                .query_row("SELECT meeting_id FROM tasks WHERE id = ?1", [task_id], |row| {
                    row.get(0)
                })
                .context("task {task_id} not found")?;
            ensure_live_meeting(tx, meeting_id)?;
            let status = if done { "done" } else { "open" };
            let updated = tx.execute(
                "UPDATE tasks SET status = ?1, updated_at = ?3 WHERE id = ?2 AND status IS NOT ?1",
                rusqlite::params![status, task_id, migrations::now_ms()],
            )?;
            if updated == 0 {
                // Same status: fine, as long as the row exists.
                tx.query_row("SELECT 1 FROM tasks WHERE id = ?1", [task_id], |_| Ok(()))
                    .optional()?
                    .context("task {task_id} not found")?;
                return Ok(());
            }
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
    }

    /// Edit the text of one action item (FR-9). The AI-owned `item_key` stays
    /// put, so the row keeps its MCP identity across the edit. Unknown task ids
    /// are an explicit error.
    pub fn set_task_text(&self, task_id: i64, text: &str) -> Result<()> {
        self.transaction(|tx| {
            let meeting_id: i64 = tx
                .query_row("SELECT meeting_id FROM tasks WHERE id = ?1", [task_id], |row| {
                    row.get(0)
                })
                .context("task {task_id} not found")?;
            ensure_live_meeting(tx, meeting_id)?;
            let updated = tx.execute(
                "UPDATE tasks SET text = ?1, updated_at = ?3 WHERE id = ?2",
                rusqlite::params![text, task_id, migrations::now_ms()],
            )?;
            anyhow::ensure!(updated == 1, "task {task_id} not found");
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
    }

    /// Assign (or clear, with `None`) one action item's assignee as a person
    /// (FR-9/D6). A manual pick overrides the AI's voice-cluster guess, so the
    /// cluster key and the raw label are cleared and `resolved_tasks` reads the
    /// person. Unknown task ids are an explicit error.
    pub fn set_task_assignee(&self, task_id: i64, person_id: Option<i64>) -> Result<()> {
        self.transaction(|tx| {
            let meeting_id: i64 = tx
                .query_row("SELECT meeting_id FROM tasks WHERE id = ?1", [task_id], |row| {
                    row.get(0)
                })
                .context("task {task_id} not found")?;
            ensure_live_meeting(tx, meeting_id)?;
            let updated = tx.execute(
                "UPDATE tasks SET assignee_id = ?1, assignee_cluster_key = NULL, assignee_text = NULL,
                    updated_at = ?3
                 WHERE id = ?2",
                rusqlite::params![person_id, task_id, migrations::now_ms()],
            )?;
            anyhow::ensure!(updated == 1, "task {task_id} not found");
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
    }

    /// Search the transcript and the meeting titles, returned as meeting
    /// summaries (FR-11, task 2.1). Meeting-level view of
    /// [`Self::search_meeting_hits`].
    pub fn search_meetings(&self, query: &str) -> Result<Vec<MeetingSummary>> {
        Ok(self
            .search_meeting_hits(query)?
            .into_iter()
            .map(|result| result.meeting)
            .collect())
    }

    /// Full-text search across a meeting's title, transcript, AI summary,
    /// user note and action items. A meeting matches when every
    /// whitespace-separated term appears somewhere in it (case-insensitive
    /// substring), and the returned hits point at the matching transcript
    /// lines, summary sections, note and action items so the UI can jump
    /// straight to them. Title-only matches carry no hits.
    pub fn search_meeting_hits(&self, query: &str) -> Result<Vec<MeetingSearchResult>> {
        let raw_terms: Vec<&str> = query.split_whitespace().collect();
        if raw_terms.is_empty() {
            return Ok(Vec::new());
        }
        let terms: Vec<String> = raw_terms.iter().map(|term| term.to_lowercase()).collect();
        let patterns: Vec<String> = raw_terms.iter().map(|term| like_pattern(term)).collect();

        // Every term must appear in at least one searchable field of the
        // meeting. Substring LIKE is the prefilter (instead of FTS5) because it
        // also matches inside CJK text, where the default FTS tokenizer keeps a
        // whole run of characters as one token; like_pattern escapes `%`/`_`
        // so user input stays literal and can never inject query syntax.
        let term_clauses = (1..=patterns.len())
            .map(|i| {
                format!(
                    "(LOWER(m.title) LIKE ?{i} ESCAPE '\\' \
                      OR LOWER(COALESCE(m.user_scratchpad, '')) LIKE ?{i} ESCAPE '\\' \
                      OR LOWER(COALESCE(m.enhanced_summary, '')) LIKE ?{i} ESCAPE '\\' \
                      OR EXISTS (SELECT 1 FROM segments s \
                                 WHERE s.meeting_id = m.id \
                                   AND LOWER(s.text) LIKE ?{i} ESCAPE '\\') \
                      OR EXISTS (SELECT 1 FROM tasks t \
                                 WHERE t.meeting_id = m.id \
                                   AND LOWER(t.text) LIKE ?{i} ESCAPE '\\'))"
                )
            })
            .collect::<Vec<_>>()
            .join(" AND ");
        let sql = format!(
            "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                    (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id),
                    m.folder_id
             FROM meetings m
             WHERE m.deleted_at IS NULL AND ({term_clauses})
             ORDER BY m.started_at DESC"
        );

        let conn = self.lock_conn();
        let meetings: Vec<MeetingSummary> = {
            let mut stmt = conn.prepare(&sql)?;
            let params = patterns.iter().map(String::as_str);
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), row_to_summary)?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };

        let mut results = Vec::with_capacity(meetings.len());
        for meeting in meetings {
            let hits = meeting_search_hits(&conn, &meeting, &terms)?;
            results.push(MeetingSearchResult { meeting, hits });
        }
        Ok(results)
    }

    /// Tombstone a meeting (design: deletion is a tombstone). The transaction
    /// stamps
    /// `deleted_at`, refreshes `updated_at`, bumps the local revision and
    /// queues every manifest file for deferred removal under that revision
    /// (design: cleanup retries under the revision). Children — segments, FTS
    /// rows, highlights,
    /// the file manifest — stay for sync; only the local audio cache row is
    /// evicted, because its file goes with the meeting. Deleting an
    /// already-deleted meeting is a no-op; an unknown id stays an error.
    pub fn delete_meeting(&self, id: i64) -> Result<()> {
        self.transaction(|tx| {
            let (uuid, deleted): (String, bool) = tx
                .query_row(
                    "SELECT uuid, deleted_at IS NOT NULL FROM meetings WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("meeting {id} not found"))?;
            if deleted {
                return Ok(());
            }
            let mut stmt =
                tx.prepare("SELECT relative_path FROM meeting_files WHERE meeting_id = ?1")?;
            let relatives = stmt
                .query_map([id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            tx.execute(
                "UPDATE meetings SET deleted_at = ?2, updated_at = ?2
                 WHERE id = ?1 AND deleted_at IS NULL",
                rusqlite::params![id, migrations::now_ms()],
            )?;
            bump_meeting_revision(tx, id)?;
            let revision: i64 =
                tx.query_row("SELECT sync_version FROM meetings WHERE id = ?1", [id], |row| {
                    row.get(0)
                })?;
            for relative in &relatives {
                tx.execute(
                    "INSERT OR IGNORE INTO pending_file_deletions
                        (meeting_uuid, revision, relative_path)
                     VALUES (?1, ?2, ?3)",
                    rusqlite::params![uuid, revision, relative],
                )?;
            }
            // The file behind the cache row is removed with the meeting, so
            // the local cache row goes while children stay for sync.
            tx.execute("DELETE FROM listen_audio WHERE meeting_id = ?1", [id])?;
            Ok(())
        })?;
        // Best-effort removal of the queued files right away; a failure keeps
        // its pending row for the next launch's retry pass.
        migrations::remove_pending_deletions(
            &self.lock_conn(),
            self.audio_dir().parent().expect("audio dir is never the root"),
        );
        Ok(())
    }

    /// Store (or replace) a meeting's recording metadata after the recorder
    /// finalized its file. One row per meeting (D4). Replacing keeps the
    /// row's original uuid identity and refreshes `updated_at`. The same
    /// transaction generates the logical file manifest (design: the manifest
    /// is written when a new recording completes); re-recording keeps the
    /// manifest's uuid, so a re-attached
    /// cache reuses one file identity.
    pub fn save_audio(&self, audio: &AudioRecording) -> Result<()> {
        // Hashing reads the whole file, so it runs outside the write lock
        // (design: the manifest carries size and SHA-256).
        let sha256 = file_sha256(Path::new(&audio.path))?;
        let relative_path = self.relative_recording_path(&audio.path)?;
        let mime_type = format!("audio/{}", audio.codec);
        self.transaction(|tx| {
            ensure_live_meeting(tx, audio.meeting_id)?;
            let now = migrations::now_ms();
            tx.execute(
                "INSERT INTO listen_audio
                    (uuid, meeting_id, path, codec, sample_rate, channels, duration_ms, bytes,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(meeting_id) DO UPDATE SET
                    path = excluded.path,
                    codec = excluded.codec,
                    sample_rate = excluded.sample_rate,
                    channels = excluded.channels,
                    duration_ms = excluded.duration_ms,
                    bytes = excluded.bytes,
                    created_at = excluded.created_at,
                    updated_at = excluded.updated_at",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    audio.meeting_id,
                    audio.path,
                    audio.codec,
                    audio.sample_rate,
                    audio.channels,
                    audio.duration_ms,
                    audio.bytes,
                    audio.created_at,
                    now,
                ],
            )?;
            tx.execute(
                "INSERT INTO meeting_files
                    (uuid, meeting_id, kind, relative_path, size_bytes, sha256, duration_ms,
                     mime_type, created_at, updated_at)
                 VALUES (?1, ?2, 'recording', ?3, ?4, ?5, ?6, ?7, ?8, ?8)
                 ON CONFLICT(meeting_id, kind, relative_path) DO UPDATE SET
                    size_bytes = excluded.size_bytes,
                    sha256 = excluded.sha256,
                    duration_ms = excluded.duration_ms,
                    mime_type = excluded.mime_type,
                    updated_at = excluded.updated_at",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    audio.meeting_id,
                    relative_path,
                    audio.bytes,
                    sha256,
                    audio.duration_ms,
                    mime_type,
                    now,
                ],
            )?;
            // A finalized (or replaced) recording is always a sync-worthy change.
            bump_meeting_revision(tx, audio.meeting_id)?;
            Ok(())
        })
    }

    /// Record a saved note attachment in the logical file manifest and mark
    /// the meeting changed (design: manifest rows are written on attachment
    /// save). The foreign key
    /// refuses a meeting that no longer exists.
    pub fn save_attachment_manifest(
        &self,
        meeting_id: i64,
        reference: &str,
        size_bytes: i64,
        sha256: &str,
        mime_type: &str,
    ) -> Result<()> {
        self.transaction(|tx| {
            ensure_live_meeting(tx, meeting_id)?;
            let now = migrations::now_ms();
            tx.execute(
                "INSERT INTO meeting_files
                    (uuid, meeting_id, kind, relative_path, size_bytes, sha256, mime_type,
                     created_at, updated_at)
                 VALUES (?1, ?2, 'attachment', ?3, ?4, ?5, ?6, ?7, ?7)
                 ON CONFLICT(meeting_id, kind, relative_path) DO UPDATE SET
                    size_bytes = excluded.size_bytes,
                    sha256 = excluded.sha256,
                    mime_type = excluded.mime_type,
                    updated_at = excluded.updated_at",
                rusqlite::params![
                    uuid::Uuid::new_v4().to_string(),
                    meeting_id,
                    reference,
                    size_bytes,
                    sha256,
                    mime_type,
                    now,
                ],
            )?;
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
    }

    /// A meeting's recording metadata, or `None` when it has none.
    pub fn get_audio(&self, meeting_id: i64) -> Result<Option<AudioRecording>> {
        load_audio(&self.lock_conn(), meeting_id, self.audio_dir())
    }

    /// Drop a meeting's recording on its own (FR: independent deletion): the
    /// file and its metadata row go, while the meeting, its segments and its
    /// highlights stay untouched. Unknown ids are a no-op. Only the local
    /// cache is evicted (design: audio-only deletion evicts the cache only):
    /// the logical manifest
    /// row survives, so the recording stays part of the meeting's inventory.
    pub fn delete_audio(&self, meeting_id: i64) -> Result<()> {
        let path = self.transaction(|tx| {
            let path = tx
                .query_row(
                    "SELECT path FROM listen_audio WHERE meeting_id = ?1",
                    [meeting_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            // Cache-only eviction: neither the revision nor `dirty` moves,
            // the logical inventory is unchanged (design: audio-only eviction
            // keeps revision, dirty and deleted_at untouched).
            tx.execute("DELETE FROM listen_audio WHERE meeting_id = ?1", [meeting_id])?;
            Ok(path)
        })?;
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
        self.transaction(|tx| {
            let meeting_id: i64 = tx
                .query_row(
                    "SELECT meeting_id FROM segments WHERE id = ?1",
                    [segment_id],
                    |row| row.get(0),
                )
                .context("segment {segment_id} not found")?;
            ensure_live_meeting(tx, meeting_id)?;
            let changed = if highlighted {
                tx.execute(
                    "INSERT INTO segment_highlights (uuid, segment_id, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?3)
                     ON CONFLICT(segment_id) DO NOTHING",
                    rusqlite::params![uuid::Uuid::new_v4().to_string(), segment_id, now_ms],
                )? == 1
            } else {
                tx.execute("DELETE FROM segment_highlights WHERE segment_id = ?1", [segment_id])? > 0
            };
            // Highlighting an already-highlighted (or unhighlighted) segment
            // writes nothing and leaves the revision untouched.
            if changed {
                bump_meeting_revision(tx, meeting_id)?;
            }
            Ok(())
        })
    }

    /// All ordinary people rows. The reserved Unknown Speaker system row is
    /// excluded: it is not a person the directory can select, rename or delete
    /// (design: identity is independent of its display name).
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
            "SELECT id, name, kind, is_self FROM people WHERE is_system = 0 ORDER BY name COLLATE NOCASE",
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
                    (SELECT count(*) FROM meeting_participants mp
                      JOIN meetings m ON m.id = mp.meeting_id AND m.deleted_at IS NULL
                      WHERE mp.person_id = p.id),
                    (SELECT count(*) FROM resolved_tasks t
                      WHERE t.status = 'open'
                        AND (t.assignee_person_id = p.id OR t.requester_person_id = p.id))
             FROM people p WHERE p.is_system = 0 ORDER BY p.name COLLATE NOCASE",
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
            "SELECT count(DISTINCT mp.meeting_id) FROM meeting_participants mp
             JOIN meetings m ON m.id = mp.meeting_id AND m.deleted_at IS NULL
             WHERE mp.person_id = ?1",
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

    /// The company directory (D5): every company currently linked to at least one
    /// person, by display name. A company with no people left is hidden but kept,
    /// so its edits survive identifier churn.
    pub fn list_companies(&self) -> Result<Vec<CompanySummary>> {
        let conn = self.lock_conn();
        ensure_companies(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT c.id, c.domain, c.name FROM companies c
             WHERE EXISTS (SELECT 1 FROM person_companies pc WHERE pc.domain = c.domain)
             ORDER BY c.name COLLATE NOCASE, c.domain",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(CompanySummary {
                id: row.get(0)?,
                domain: row.get(1)?,
                name: row.get(2)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Everything the company view shows for one company (D5/D6): the editable
    /// name and notes plus the derived people, meetings and open action items.
    pub fn company_detail(&self, domain: &str) -> Result<CompanyDetail> {
        let conn = self.lock_conn();
        ensure_companies(&conn)?;
        let (id, name, notes) = conn
            .query_row(
                "SELECT id, name, notes FROM companies WHERE domain = ?1",
                [domain],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .with_context(|| format!("company {domain} not found"))?;
        Ok(CompanyDetail {
            id,
            name,
            notes,
            people: company_people_of(&conn, domain)?,
            meetings: company_meetings_of(&conn, domain)?,
            tasks: company_tasks_of(&conn, domain)?,
            domain: domain.to_string(),
        })
    }

    /// Update a company's display name and notes (D4); the domain is immutable,
    /// so the automatic derivation keeps working. An empty name is rejected.
    pub fn update_company(&self, domain: &str, name: &str, notes: Option<&str>) -> Result<()> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "company name cannot be empty");
        let conn = self.lock_conn();
        let changed = conn.execute(
            "UPDATE companies SET name = ?2, notes = ?3, updated_at = ?4 WHERE domain = ?1",
            rusqlite::params![domain, name, notes, chrono::Utc::now().timestamp_millis()],
        )?;
        anyhow::ensure!(changed == 1, "company {domain} not found");
        Ok(())
    }

    /// Every Space, by name (`entities(entity_type='folder')` rows). The
    /// sidebar lists these alongside the built-in "My Notes"; the built-in
    /// item is not a row and so never appears here.
    pub fn list_spaces(&self) -> Result<Vec<Space>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT id, name FROM entities WHERE entity_type = 'folder'
             ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Space {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Create a Space and return it. Space names are unique
    /// (`UNIQUE(entity_type, name)`), so a duplicate fails instead of silently
    /// merging two Spaces.
    pub fn create_space(&self, name: &str) -> Result<Space> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "space name cannot be empty");
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO entities (entity_type, name) VALUES ('folder', ?1)",
            [name],
        )
        .with_context(|| format!("a Space named \"{name}\" already exists"))?;
        Ok(Space {
            id: conn.last_insert_rowid(),
            name: name.to_string(),
        })
    }

    /// Rename a Space. Its meetings keep their `folder_id`, so they follow the
    /// rename; an empty name is rejected and a duplicate fails like `create`.
    pub fn rename_space(&self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "space name cannot be empty");
        let conn = self.lock_conn();
        let changed = conn
            .execute(
                "UPDATE entities SET name = ?2 WHERE id = ?1 AND entity_type = 'folder'",
                rusqlite::params![id, name],
            )
            .with_context(|| format!("a Space named \"{name}\" already exists"))?;
        anyhow::ensure!(changed == 1, "space {id} not found");
        Ok(())
    }

    /// Delete a Space. Its meetings are not deleted: `meetings.folder_id` is
    /// `ON DELETE SET NULL`, so they fall back to "My Notes".
    pub fn delete_space(&self, id: i64) -> Result<()> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "DELETE FROM entities WHERE id = ?1 AND entity_type = 'folder'",
            [id],
        )?;
        anyhow::ensure!(changed == 1, "space {id} not found");
        Ok(())
    }

    /// File a meeting into a Space (`Some(id)`) or back to "My Notes"
    /// (`None`). The target must be an existing Space so a stale id from the
    /// UI is rejected instead of silently unfiling the meeting.
    pub fn set_meeting_folder(&self, meeting_id: i64, folder_id: Option<i64>) -> Result<()> {
        self.transaction(|tx| {
            if let Some(folder_id) = folder_id {
                let exists = tx
                    .query_row(
                        "SELECT 1 FROM entities WHERE id = ?1 AND entity_type = 'folder'",
                        [folder_id],
                        |_| Ok(()),
                    )
                    .optional()?;
                anyhow::ensure!(exists.is_some(), "space {folder_id} not found");
            }
            // `folder_id IS NOT ?2` keeps a same-value rewrite from bumping the
            // revision; SQL NULL never compares equal, so clearing still counts.
            let changed = tx.execute(
                "UPDATE meetings SET folder_id = ?2
                 WHERE id = ?1 AND folder_id IS NOT ?2 AND deleted_at IS NULL",
                rusqlite::params![meeting_id, folder_id],
            )?;
            if changed == 0 {
                ensure_live_meeting(tx, meeting_id)?;
                return Ok(());
            }
            bump_meeting_revision(tx, meeting_id)?;
            Ok(())
        })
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
    /// semantics depend on that row staying stable. A rename targets a person
    /// id and may reuse another person's display name (design): two people can
    /// share a name, and the id keeps them apart.
    pub fn rename_speaker(&self, id: i64, name: &str) -> Result<()> {
        anyhow::ensure!(
            id != self.unknown_speaker_id,
            "cannot rename the Unknown Speaker"
        );
        self.transaction(|tx| {
            anyhow::ensure!(!name.trim().is_empty(), "choose a person's name");
            let old: String = tx
                .query_row("SELECT name FROM people WHERE id=?1", [id], |r| r.get(0))
                .with_context(|| format!("speaker {id} not found"))?;
            tx.execute("UPDATE people SET name=?1, updated_at=?2 WHERE id=?3",
                rusqlite::params![name, migrations::now_ms(), id])?;
            // The new name may have been one of this person's name identifiers; it is the name now.
            tx.execute("DELETE FROM person_identifiers WHERE person_id=?1 AND kind='name' AND value=?2", rusqlite::params![id, name])?;
            // The old name stays resolvable: a later meeting that shows it lands on the same person.
            naming::record_name(tx, id, &old, "manual")?;
            // Every meeting the person spoke in carries the new display name.
            let meeting_ids = person_meeting_ids(tx, id)?;
            for meeting_id in meeting_ids {
                // Tombstoned meetings keep their revision frozen for sync.
                if is_live_meeting(tx, meeting_id)? {
                    bump_meeting_revision(tx, meeting_id)?;
                }
            }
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
        self.transaction(|tx| {
            // Collect the meetings before the rows are rewritten.
            let meeting_ids = person_meeting_ids(tx, id)?;
            tx.execute("UPDATE segments AS s SET speaker_id=NULL, updated_at=?2,
                speaker_label=(SELECT 'Speaker ' || c.display_index FROM meeting_speakers c
                    WHERE c.meeting_id=s.meeting_id AND c.cluster_key=s.cluster_key)
                WHERE speaker_id=?1 AND cluster_key IS NOT NULL", [id, migrations::now_ms()])?;
            // A deleted person must not come back through the automatic naming, so the cluster
            // stays unknown but locked.
            tx.execute("UPDATE meeting_speakers SET speaker_id=NULL, name_source='manual', bound_score=NULL,
                updated_at=?2 WHERE speaker_id=?1", [id, migrations::now_ms()])?;
            tx.execute(
                "UPDATE segments SET speaker_id = ?1, updated_at = ?3 WHERE speaker_id = ?2",
                rusqlite::params![self.unknown_speaker_id, id, migrations::now_ms()],
            )?;
            tx.execute("DELETE FROM people WHERE id = ?1", [id])?;
            for meeting_id in meeting_ids {
                // Tombstoned meetings keep their revision frozen for sync.
                if is_live_meeting(tx, meeting_id)? {
                    bump_meeting_revision(tx, meeting_id)?;
                }
            }
            Ok(())
        })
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
            "UPDATE people SET kind = ?1, updated_at = ?3 WHERE id = ?2",
            rusqlite::params![kind, id, migrations::now_ms()],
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
            let now = migrations::now_ms();
            tx.execute("UPDATE people SET is_self = 0, updated_at = ?1 WHERE is_self = 1", [now])?;
            if let Some(id) = id {
                let changed = tx.execute(
                    "UPDATE people SET is_self = 1, updated_at = ?2 WHERE id = ?1",
                    [id, now],
                )?;
                anyhow::ensure!(changed == 1, "person {id} not found");
            }
            Ok(())
        })
    }

    pub(crate) fn lock_conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.lock_conn()
    }
}

/// Record that a meeting's local content changed: bump `sync_version`, mark
/// the row dirty for the sync queue and refresh `updated_at`. Callers invoke
/// this inside their write transaction, so a rollback keeps all three fields
/// untouched; `remote_version` and `created_at` are never written here.
pub(crate) fn bump_meeting_revision(conn: &Connection, meeting_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE meetings SET sync_version = sync_version + 1, dirty = 1, updated_at = ?2
         WHERE id = ?1",
        rusqlite::params![meeting_id, migrations::now_ms()],
    )?;
    Ok(())
}

/// Whether the meeting still exists and is not tombstoned. Person-wide
/// rewrites use this to keep a tombstone's revision frozen (spec: a
/// tombstone's revision never changes from a late write).
pub(crate) fn is_live_meeting(conn: &Connection, meeting_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT deleted_at IS NULL FROM meetings WHERE id = ?1",
            [meeting_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

/// Reject a late write to a tombstoned meeting (spec: a late write fails and
/// adds no children, never touching the tombstone's revision). Not-found and
/// deleted are distinct errors;
/// an alive meeting passes silently.
pub(crate) fn ensure_live_meeting(conn: &Connection, meeting_id: i64) -> Result<()> {
    let deleted: Option<bool> = conn
        .query_row(
            "SELECT deleted_at IS NOT NULL FROM meetings WHERE id = ?1",
            [meeting_id],
            |row| row.get(0),
        )
        .optional()?;
    match deleted {
        None => anyhow::bail!("meeting {meeting_id} not found"),
        Some(true) => anyhow::bail!("meeting {meeting_id} is deleted"),
        Some(false) => Ok(()),
    }
}

/// Every meeting a person appears in, through segments or speaker clusters —
/// the cross-meeting collection that rename/delete must bump before the rows
/// are rewritten.
pub(crate) fn person_meeting_ids(conn: &Connection, person_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT meeting_id FROM segments WHERE speaker_id = ?1
         UNION SELECT meeting_id FROM meeting_speakers WHERE speaker_id = ?1",
    )?;
    let ids = stmt.query_map([person_id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

fn row_to_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<MeetingSummary> {
    Ok(MeetingSummary {
        id: row.get(0)?,
        mode: row.get(1)?,
        title: row.get(2)?,
        started_at: row.get(3)?,
        ended_at: row.get(4)?,
        segment_count: row.get(5)?,
        folder_id: row.get(6)?,
    })
}

/// Build the `%term%` pattern search feeds to `LIKE ... ESCAPE '\'`:
/// the wildcards `\`, `%` and `_` are escaped so a term only ever matches its
/// literal characters. The term is ASCII-lowercased to line up with
/// `LOWER(...)`, which SQLite also folds for ASCII only.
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

/// Byte offset of the first case-insensitive occurrence of `needle` in
/// `haystack`. The folded copy maps 1:1 onto the original while lowercase keeps
/// every character's byte width (ASCII, CJK, most scripts); the rare expansion
/// case (e.g. a ligature or Turkish `İ`) falls back to comparing char windows.
fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay_lower = haystack.to_lowercase();
    let needle_lower = needle.to_lowercase();
    if hay_lower.len() == haystack.len() {
        return hay_lower.find(&needle_lower);
    }
    let needle_chars = needle.chars().count();
    let chars: Vec<(usize, char)> = haystack.char_indices().collect();
    for start in 0..chars.len() {
        let end = start + needle_chars;
        if end > chars.len() {
            break;
        }
        let end_offset = chars.get(end).map_or(haystack.len(), |(offset, _)| *offset);
        if haystack[chars[start].0..end_offset].to_lowercase() == needle_lower {
            return Some(chars[start].0);
        }
    }
    None
}

/// The earliest byte offset at which any query term occurs in `text`.
fn first_match(text: &str, terms: &[String]) -> Option<usize> {
    terms.iter().filter_map(|term| find_ci(text, term)).min()
}

/// Collapse whitespace runs to one space so markdown line breaks read as a
/// single-line snippet.
fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A one-line excerpt around the first matched term: up to 40 characters
/// before and 80 after it, ellipses on truncated sides.
fn search_snippet(text: &str, terms: &[String]) -> String {
    const BEFORE: usize = 40;
    const AFTER: usize = 80;
    let chars: Vec<char> = text.chars().collect();
    let Some(offset) = first_match(text, terms) else {
        let head: String = chars.iter().take(BEFORE + AFTER).collect();
        return collapse_whitespace(&head);
    };
    let match_start = text[..offset].chars().count();
    let match_len = terms
        .iter()
        .filter(|term| find_ci(text, term) == Some(offset))
        .map(|term| term.chars().count())
        .max()
        .unwrap_or(0);
    let start = match_start.saturating_sub(BEFORE);
    let end = (match_start + match_len + AFTER).min(chars.len());
    let body: String = chars[start..end].iter().collect();
    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.push_str(&collapse_whitespace(&body));
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}

/// Collect the individual matching places of one meeting: transcript lines,
/// summary sections, note and action items. The meeting already passed the
/// all-terms filter, so a field yields hits whenever any term occurs in it.
fn meeting_search_hits(
    conn: &Connection,
    meeting: &MeetingSummary,
    terms: &[String],
) -> Result<Vec<SearchHit>> {
    let mut hits = Vec::new();

    // Transcript: prefer lines holding more query terms, then show the chosen
    // ones in speaking order.
    let segments: Vec<(i64, i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, start_ms, text FROM segments
             WHERE meeting_id = ?1
             ORDER BY start_ms ASC, id ASC",
        )?;
        let rows = stmt
            .query_map([meeting.id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut matched_segments: Vec<(usize, i64, i64, String)> = segments
        .into_iter()
        .filter_map(|(id, start_ms, text)| {
            let matched =
                terms.iter().filter(|term| find_ci(&text, term).is_some()).count();
            (matched > 0).then_some((matched, start_ms, id, text))
        })
        .collect();
    matched_segments
        .sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    matched_segments.truncate(SEARCH_HITS_PER_KIND);
    matched_segments.sort_by_key(|(_, start_ms, id, _)| (*start_ms, *id));
    for (_, start_ms, id, text) in matched_segments {
        hits.push(SearchHit {
            kind: SearchHitKind::Transcript,
            snippet: search_snippet(&text, terms),
            section_title: None,
            segment_id: Some(id),
            task_id: None,
            start_ms: Some(start_ms),
        });
    }

    let (note, summary_raw): (Option<String>, Option<String>) = conn.query_row(
        "SELECT user_scratchpad, enhanced_summary FROM meetings WHERE id = ?1",
        [meeting.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    // AI summary: one hit per matching section.
    let sections = parse_json_column::<SummarySection>(
        &summary_raw,
        "enhanced_summary",
        meeting.id,
    )
    .unwrap_or_default();
    let mut summary_hits = 0;
    for section in sections {
        if summary_hits >= SEARCH_HITS_PER_KIND {
            break;
        }
        let title_hit = first_match(&section.title, terms).is_some();
        let content_hit = first_match(&section.content, terms).is_some();
        if !title_hit && !content_hit {
            continue;
        }
        let (snippet, section_title) = if content_hit {
            (
                search_snippet(&section.content, terms),
                (!section.title.trim().is_empty()).then(|| section.title.clone()),
            )
        } else {
            (section.title.clone(), None)
        };
        hits.push(SearchHit {
            kind: SearchHitKind::Summary,
            snippet,
            section_title,
            segment_id: None,
            task_id: None,
            start_ms: None,
        });
        summary_hits += 1;
    }

    // My Note: a single hit with an excerpt around the match.
    if let Some(note) = note.as_deref() {
        if first_match(note, terms).is_some() {
            hits.push(SearchHit {
                kind: SearchHitKind::Note,
                snippet: search_snippet(note, terms),
                section_title: None,
                segment_id: None,
                task_id: None,
                start_ms: None,
            });
        }
    }

    // Todo list: one hit per matching action item.
    let tasks: Vec<(i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, text FROM tasks WHERE meeting_id = ?1 ORDER BY position ASC, id ASC",
        )?;
        let rows = stmt
            .query_map([meeting.id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows
    };
    let mut todo_hits = 0;
    for (id, text) in tasks {
        if todo_hits >= SEARCH_HITS_PER_KIND {
            break;
        }
        if first_match(&text, terms).is_none() {
            continue;
        }
        hits.push(SearchHit {
            kind: SearchHitKind::Todo,
            snippet: search_snippet(&text, terms),
            section_title: None,
            task_id: Some(id),
            segment_id: None,
            start_ms: None,
        });
        todo_hits += 1;
    }

    Ok(hits)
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
/// row. A row whose file is gone reports `None` too — after probing the
/// legacy `meeting-{id}.flac` name (design: the legacy recording name stays
/// playable), so a recording
/// whose stored path went stale stays playable. The probe is read-only: the
/// stored path wins once its file exists again.
fn load_audio(
    conn: &Connection,
    meeting_id: i64,
    audio_dir: &Path,
) -> Result<Option<AudioRecording>> {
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
    match audio {
        Some(audio) if Path::new(&audio.path).is_file() => Ok(Some(audio)),
        Some(mut audio) => {
            let legacy = audio_dir.join(format!("meeting-{meeting_id}.flac"));
            if legacy.is_file() {
                warn!(
                    "meeting {meeting_id}: stored recording {} is missing; using legacy name {}",
                    audio.path,
                    legacy.display()
                );
                audio.path = legacy.to_string_lossy().into_owned();
                Ok(Some(audio))
            } else {
                warn!(
                    "meeting {meeting_id}: recording {} is missing; reporting no audio",
                    audio.path
                );
                Ok(None)
            }
        }
        None => Ok(None),
    }
}

/// Streaming SHA-256 of a file, hex-encoded (design: the manifest carries it).
fn file_sha256(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(format!("{:x}", hasher.finalize()))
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

/// Create the company row for every non-public email domain `person` has, so a
/// company exists as soon as an email carries its domain. The display name
/// defaults to the domain; existing rows keep their edits.
pub(crate) fn ensure_companies_for_person(conn: &Connection, person_id: i64) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute(
        // UUID_V4_SQL is a constant SQL expression spliced into the statement,
        // so every inserted row gets its own fresh uuid.
        &format!(
            "INSERT INTO companies (domain, name, uuid, created_at, updated_at)
             SELECT DISTINCT pc.domain, pc.domain, {uuid}, ?2, ?2 FROM person_companies pc
             WHERE pc.person_id = ?1 AND pc.domain NOT IN (SELECT domain FROM companies)",
            uuid = migrations::UUID_V4_SQL,
        ),
        rusqlite::params![person_id, now],
    )?;
    Ok(())
}

/// Create the company row for every email domain currently linked to any person,
/// so a database that predates the `companies` table still shows its companies.
/// Existing rows keep their edits; a company is never removed.
fn ensure_companies(conn: &Connection) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    conn.execute(
        &format!(
            "INSERT INTO companies (domain, name, uuid, created_at, updated_at)
             SELECT DISTINCT domain, domain, {uuid}, ?1, ?1 FROM person_companies
             WHERE domain NOT IN (SELECT domain FROM companies)",
            uuid = migrations::UUID_V4_SQL,
        ),
        rusqlite::params![now],
    )?;
    Ok(())
}

/// Companies a person works at (D5): the stored identity plus its editable name,
/// keyed by the non-public email domain the `person_companies` view derives.
fn companies_of(conn: &Connection, person_id: i64) -> Result<Vec<CompanyRef>> {
    ensure_companies_for_person(conn, person_id)?;
    let mut stmt = conn.prepare(
        "SELECT COALESCE(c.name, pc.domain), pc.domain
         FROM (SELECT DISTINCT domain FROM person_companies WHERE person_id = ?1) pc
         LEFT JOIN companies c ON c.domain = pc.domain
         ORDER BY pc.domain",
    )?;
    let rows = stmt.query_map([person_id], |row| {
        Ok(CompanyRef {
            name: row.get(0)?,
            domain: row.get(1)?,
        })
    })?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// People linked to a company (D5), derived from their email domains.
fn company_people_of(conn: &Connection, domain: &str) -> Result<Vec<CompanyPerson>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT p.id, p.name
         FROM person_companies pc JOIN people p ON p.id = pc.person_id
         WHERE pc.domain = ?1
         ORDER BY p.name COLLATE NOCASE",
    )?;
    let rows = stmt.query_map([domain], |row| {
        Ok(CompanyPerson {
            id: row.get(0)?,
            name: row.get(1)?,
        })
    })?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// Meetings that included anyone at the company (D5), most recent first.
fn company_meetings_of(conn: &Connection, domain: &str) -> Result<Vec<MeetingSummary>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id),
                m.folder_id
         FROM meetings m
         WHERE m.deleted_at IS NULL
           AND m.id IN (SELECT mp.meeting_id FROM person_companies pc
                        JOIN meeting_participants mp ON mp.person_id = pc.person_id
                        WHERE pc.domain = ?1)
         ORDER BY m.started_at DESC",
    )?;
    let rows = stmt.query_map([domain], row_to_summary)?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// Open action items assigned to anyone at the company (D6), read from
/// `resolved_tasks` so a task keeps up with renaming and merges.
fn company_tasks_of(conn: &Connection, domain: &str) -> Result<Vec<TaskDebt>> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.meeting_id, t.text, t.assignee_name, t.requester_name, t.due_at
         FROM resolved_tasks t
         WHERE t.status = 'open'
           AND t.assignee_person_id IN (SELECT person_id FROM person_companies WHERE domain = ?1)
         ORDER BY t.meeting_id DESC, t.position ASC, t.id ASC",
    )?;
    let rows = stmt.query_map([domain], task_debt_row)?;
    rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
}

/// Meetings a person joined (D5), read from the participation table so a
/// meeting they stayed silent in still shows. Most recent first.
fn meetings_of(conn: &Connection, person_id: i64) -> Result<Vec<MeetingSummary>> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.mode, m.title, m.started_at, m.ended_at,
                (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id),
                m.folder_id
         FROM meeting_participants mp
         JOIN meetings m ON m.id = mp.meeting_id AND m.deleted_at IS NULL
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
         JOIN meetings m ON m.id = a.meeting_id AND m.deleted_at IS NULL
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

/// Ensure the reserved Unknown Speaker system row exists and return its id
/// (P4). The row is found by its reserved `is_system` flag, never by its
/// display name, so a real person can share the label and reopening the
/// database reuses the same row (design: identity is independent of name).
fn ensure_unknown_speaker(conn: &Connection) -> Result<i64> {
    if let Some(id) = conn
        .query_row("SELECT id FROM people WHERE is_system = 1", [], |row| row.get(0))
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO people (uuid, name, is_system, created_at, updated_at)
         VALUES (?1, ?2, 1, ?3, ?3)",
        params![
            uuid::Uuid::new_v4().to_string(),
            UNKNOWN_SPEAKER,
            migrations::now_ms()
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_meeting(conn: &Connection, mode: &str) -> i64 {
        conn.execute(
            "INSERT INTO meetings (uuid, mode, title, started_at, created_at, updated_at)
             VALUES (?2, ?1, 't', 1, 1, 1)",
            rusqlite::params![mode, uuid::Uuid::new_v4().to_string()],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_segment(conn: &Connection, meeting_id: i64, speaker_id: i64, text: &str) -> i64 {
        conn.execute(
            "INSERT INTO segments (uuid, meeting_id, speaker_id, start_ms, end_ms, text, created_at, updated_at)
             VALUES (?2, ?1, ?3, 0, 1, ?4, 1, 1)",
            rusqlite::params![meeting_id, uuid::Uuid::new_v4().to_string(), speaker_id, text],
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

    /// Seed one roster participant row directly.
    fn insert_participant(conn: &Connection, meeting: i64, person: i64) {
        conn.execute(
            "INSERT INTO meeting_participants (meeting_id, person_id, source, uuid, created_at, updated_at)
             VALUES (?1, ?2, 'roster', ?3, 1, 1)",
            rusqlite::params![meeting, person, uuid::Uuid::new_v4().to_string()],
        )
        .unwrap();
    }

    #[test]
    fn fresh_database_is_stamped_with_the_latest_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("listen.db");
        StorageManager::open_at(&db_path).unwrap();

        // Read the stamp through a separate connection, the way the MCP
        // server would see it.
        let conn = Connection::open(&db_path).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, crate::listen::migrations::LATEST_VERSION);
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
            "companies",
            "meeting_participants",
            "segments",
            "segments_fts",
            "voice_profile_prototypes",
            "meeting_speaker_centroids",
            "listen_audio",
            "segment_highlights",
            "agent_sessions",
            "agent_session_agents",
            "agent_messages",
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

    /// Insert a meeting the way a legacy upgrade leaves it: an identity but
    /// no device provenance, because history predates device tracking.
    fn insert_legacy_meeting(conn: &Connection) -> i64 {
        let uuid = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO meetings (uuid, mode, title, started_at, created_at, updated_at)
             VALUES (?1, 'meeting', 'Legacy', 1000, 1000, 1000)",
            [&uuid],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    /// Same install, second startup: the id comes back from the private
    /// config file, the `devices` row is refreshed in place, no second row.
    #[test]
    fn device_registration_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let first = StorageManager::open_at(&path).unwrap();
        let id = first.device_id().to_string();
        let seen: i64 = first
            .conn()
            .query_row(
                "SELECT last_seen FROM devices WHERE device_id = ?1",
                [&id],
                |row| row.get(0),
            )
            .unwrap();
        drop(first);

        let second = StorageManager::open_at(&path).unwrap();
        assert_eq!(second.device_id(), id);
        let rows: i64 = second
            .conn()
            .query_row("SELECT count(*) FROM devices", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let (last_seen, name): (i64, String) = second
            .conn()
            .query_row(
                "SELECT last_seen, name FROM devices WHERE device_id = ?1",
                [&id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(last_seen >= seen);
        assert_eq!(name, tauri_plugin_os::hostname());
        // The identity lives in its own file next to the database.
        let raw = std::fs::read_to_string(dir.path().join("device.json")).unwrap();
        let config: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(config["device_id"], serde_json::json!(id));
    }

    /// Several devices registered in one database is normal history (design:
    /// multi-device registration is history). The current install must keep
    /// the id from its config
    /// file, never adopt one of the table's rows.
    #[test]
    fn device_identity_is_not_guessed_from_registered_devices() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let mgr = StorageManager::open_at(&path).unwrap();
        let mine = mgr.device_id().to_string();
        // Two other installs registered in the same database.
        mgr.conn()
            .execute_batch(
                "INSERT INTO devices (device_id, name, last_seen) VALUES
                     ('old-laptop', 'Old Laptop', 1),
                     ('desk-pc', 'Desk PC', 2);",
            )
            .unwrap();
        drop(mgr);

        let reopened = StorageManager::open_at(&path).unwrap();
        assert_eq!(reopened.device_id(), mine);
        let rows: i64 = reopened
            .conn()
            .query_row("SELECT count(*) FROM devices", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 3);
    }

    /// Copying `listen.db` to another install must not carry the identity
    /// (spec: restarts and copies). The copy has no device.json, so the new
    /// install
    /// generates its own id; the original keeps its own across restarts and
    /// the copied history keeps its unknown provenance.
    #[test]
    fn a_copied_database_gets_a_fresh_identity() {
        let source = tempfile::tempdir().unwrap();
        let source_path = source.path().join("listen.db");
        let original = StorageManager::open_at(&source_path).unwrap();
        let original_id = original.device_id().to_string();
        // A historical meeting with no known origin rides along in the copy.
        let meeting_id = insert_legacy_meeting(&original.conn());
        // Checkpoint so the copied file alone carries every committed row.
        original
            .conn()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(original);

        let copy = tempfile::tempdir().unwrap();
        std::fs::copy(&source_path, copy.path().join("listen.db")).unwrap();

        let adopted = StorageManager::open_at(&copy.path().join("listen.db")).unwrap();
        assert_ne!(adopted.device_id(), original_id);
        // The copied registration rides along as history and the new install
        // adds its own row on top; neither is guessed as "current".
        let rows: i64 = adopted
            .conn()
            .query_row("SELECT count(*) FROM devices", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 2);
        let registered: i64 = adopted
            .conn()
            .query_row(
                "SELECT count(*) FROM devices WHERE device_id = ?1",
                [adopted.device_id()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(registered, 1);
        let (origin, recording, transcription): (Option<String>, Option<String>, Option<String>) =
            adopted
                .conn()
                .query_row(
                    "SELECT origin_device_id, recording_device_id, transcription_device_id
                     FROM meetings WHERE id = ?1",
                    [meeting_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
        assert_eq!(origin, None);
        assert_eq!(recording, None);
        assert_eq!(transcription, None);
        drop(adopted);

        // The original install keeps its own identity across restarts.
        let restarted = StorageManager::open_at(&source_path).unwrap();
        assert_eq!(restarted.device_id(), original_id);
    }

    /// Registration never backfills provenance: rows that predate device
    /// tracking keep their unknown origin across startups (design: historical
    /// unknown provenance stays NULL).
    #[test]
    fn registration_never_backfills_unknown_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let first = StorageManager::open_at(&path).unwrap();
        insert_legacy_meeting(&first.conn());
        insert_legacy_meeting(&first.conn());
        drop(first);

        let second = StorageManager::open_at(&path).unwrap();
        let claimed: i64 = second
            .conn()
            .query_row(
                "SELECT count(*) FROM meetings
                 WHERE origin_device_id IS NOT NULL
                    OR recording_device_id IS NOT NULL
                    OR transcription_device_id IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(claimed, 0);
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
        // The reserved row is found by its flag, not its label (design: identity
        // is independent of the display name).
        let is_system: i64 = second
            .conn()
            .query_row(
                "SELECT is_system FROM people WHERE id = ?1",
                [second.unknown_speaker_id()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(is_system, 1);
    }

    /// The unknown speaker's display label is not its identity. Creating or
    /// looking up an ordinary person with that label must never return or claim
    /// the reserved system row: a real person may share the label, and the
    /// system row is excluded from ordinary name resolution (spec: the unknown
    /// speaker is a system record).
    #[test]
    fn the_unknown_speakers_label_is_not_its_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let system = mgr.unknown_speaker_id();
        // An ordinary person may carry the same display label as the system row.
        let ordinary = mgr.create_speaker("Unknown Speaker").unwrap();
        assert_ne!(ordinary, system);
        // Name resolution excludes the system row, so it finds only the real
        // person and never returns the reserved id.
        assert_eq!(mgr.ensure_speaker("Unknown Speaker").unwrap(), ordinary);
        // The directory lists only the ordinary person, never the system row.
        let listed = mgr.list_speakers().unwrap();
        assert!(!listed.iter().any(|p| p.id == system));
        assert!(listed.iter().any(|p| p.id == ordinary));
    }

    /// Two real people may share a display name: the explicit create path never
    /// dedupes, and the local id keeps them apart (design: person IDs are
    /// canonical, names are searchable labels).
    #[test]
    fn duplicate_display_names_are_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let first = mgr.create_speaker("Kevin").unwrap();
        let second = mgr.create_speaker("Kevin").unwrap();
        assert_ne!(first, second);
        let both: i64 = mgr
            .conn()
            .query_row("SELECT count(*) FROM people WHERE name = 'Kevin'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(both, 2);
    }

    /// A rename targets a person by id and may reuse another person's display
    /// name; both ids stay distinct and unchanged (design). The old name stays
    /// resolvable as an alias without stealing anybody's id.
    #[test]
    fn a_rename_may_reuse_another_persons_name_without_merging() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let first = mgr.create_speaker("Kevin").unwrap();
        let second = mgr.create_speaker("Carol").unwrap();
        mgr.rename_speaker(second, "Kevin").unwrap();

        let kevins: Vec<i64> = mgr
            .conn()
            .prepare("SELECT id FROM people WHERE name = 'Kevin' ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(kevins, [first, second]);
        // The renamed person kept its id: the row is still addressable by it.
        let name: String = mgr
            .conn()
            .query_row("SELECT name FROM people WHERE id = ?1", [second], |row| row.get(0))
            .unwrap();
        assert_eq!(name, "Kevin");
        // The old name resolves back to the same id, never to the other person.
        assert_eq!(mgr.ensure_speaker("Carol").unwrap(), second);
    }

    /// A database built before this change keeps its `UNIQUE(name)` constraint,
    /// which `CREATE TABLE IF NOT EXISTS` cannot remove. Opening it must stop
    /// with an actionable reset/backup error instead of failing later on a
    /// duplicate name (design: clean upgrade, no in-place migration).
    #[test]
    fn rejects_a_database_with_the_old_unique_name_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE people (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     name TEXT NOT NULL UNIQUE,
                     kind TEXT NOT NULL DEFAULT 'person',
                     is_self INTEGER NOT NULL DEFAULT 0
                 );",
            )
            .unwrap();
        }
        let error = match StorageManager::open_at(&path) {
            Ok(_) => panic!("opened a database with the old unique-name schema"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("Back up or delete"), "{error}");
    }

    #[test]
    fn companies_table_is_created_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let first = StorageManager::open_at(&path).unwrap();
        let before: i64 = first
            .conn()
            .query_row("SELECT count(*) FROM companies", [], |row| row.get(0))
            .unwrap();
        drop(first);
        // Opening an existing database re-runs the baseline schema as a no-op.
        let second = StorageManager::open_at(&path).unwrap();
        let after: i64 = second
            .conn()
            .query_row("SELECT count(*) FROM companies", [], |row| row.get(0))
            .unwrap();
        let tables: i64 = second
            .conn()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'companies'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((before, after, tables), (0, 0, 1));
    }

    /// Companies upsert from non-public email domains (D5): two people sharing a
    /// domain resolve to one company, and a public domain creates none.
    #[test]
    fn companies_upsert_from_non_public_domains() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let alice = mgr.ensure_speaker("Alice").unwrap();
        let bob = mgr.ensure_speaker("Bob").unwrap();
        mgr.add_person_email(alice, "alice@corp.com").unwrap();
        mgr.add_person_email(bob, "bob@corp.com").unwrap(); // same domain, one company
        mgr.add_person_email(alice, "alice@gmail.com").unwrap(); // public mail, no company

        let companies = mgr.list_companies().unwrap();
        assert_eq!(
            companies
                .iter()
                .map(|c| (c.domain.as_str(), c.name.as_str()))
                .collect::<Vec<_>>(),
            [("corp.com", "corp.com")],
        );
        let detail = mgr.company_detail("corp.com").unwrap();
        assert_eq!(
            detail.people.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Alice", "Bob"],
        );
    }

    /// A company shows the people linked to it, the meetings they joined and the
    /// open action items assigned to them (D5/D6).
    #[test]
    fn company_detail_lists_people_meetings_and_open_items() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let ben = mgr.ensure_speaker("Ben").unwrap();
        mgr.add_person_email(ada, "ada@corp.com").unwrap();
        mgr.add_person_email(ben, "ben@corp.com").unwrap();
        let meeting = mgr.create_active_meeting("meeting", "sync", 1_000).unwrap();
        for person in [ada, ben] {
            insert_participant(&mgr.conn(), meeting, person);
        }
        for (key, text, status) in [("k0", "send recap", "open"), ("k1", "old thing", "done")] {
            mgr.conn()
                .execute(
                    "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position, uuid, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, 1, 1)",
                    rusqlite::params![meeting, key, text, ada, status, uuid::Uuid::new_v4().to_string()],
                )
                .unwrap();
        }

        assert_eq!(mgr.list_companies().unwrap().len(), 1);
        let detail = mgr.company_detail("corp.com").unwrap();
        assert_eq!((detail.name.as_str(), detail.notes.as_deref()), ("corp.com", None));
        assert_eq!(
            detail.people.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Ada", "Ben"],
        );
        assert_eq!(detail.meetings.iter().map(|m| m.id).collect::<Vec<_>>(), [meeting]);
        assert_eq!(
            detail.tasks.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            ["send recap"],
        );
    }

    /// Renaming a company persists and its derived people and meetings stay
    /// linked; the domain never changes (D4).
    #[test]
    fn updating_a_company_keeps_its_links() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        mgr.add_person_email(ada, "ada@corp.com").unwrap();
        let meeting = mgr.create_active_meeting("meeting", "sync", 1_000).unwrap();
        insert_participant(&mgr.conn(), meeting, ada);

        mgr.update_company("corp.com", "Acme Corp", Some("key account")).unwrap();
        let detail = mgr.company_detail("corp.com").unwrap();
        assert_eq!((detail.name.as_str(), detail.notes.as_deref()), ("Acme Corp", Some("key account")));
        assert_eq!(detail.domain, "corp.com");
        assert_eq!(detail.people.iter().map(|p| p.id).collect::<Vec<_>>(), [ada]);
        assert_eq!(detail.meetings.iter().map(|m| m.id).collect::<Vec<_>>(), [meeting]);
        // The renamed company is what the person now reports.
        assert_eq!(
            mgr.person_detail(ada).unwrap().companies,
            [CompanyRef { name: "Acme Corp".into(), domain: "corp.com".into() }],
        );
        // An empty name and an unknown company are both rejected.
        assert!(mgr.update_company("corp.com", "   ", None).is_err());
        assert!(mgr.update_company("nope.example", "Nope", None).is_err());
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
            conn.execute(
                "INSERT INTO people (name, uuid, created_at, updated_at) VALUES ('Alice', ?1, 1, 1)",
                rusqlite::params![uuid::Uuid::new_v4().to_string()],
            )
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
        // Tombstone semantics: children survive their meeting's delete and
        // only the lifecycle stamp marks it gone (task 4.1).
        let n: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(n, 2, "segments survive their meeting's tombstone");
        let deleted: bool = conn
            .query_row(
                "SELECT deleted_at IS NOT NULL FROM meetings WHERE id = ?1",
                [meeting],
                |row| row.get(0),
            )
            .unwrap();
        assert!(deleted);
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
    /// the same domain counts once, and one person may have several. Each is a
    /// record carrying both its display name and its domain.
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
        assert_eq!(
            mgr.person_detail(alice).unwrap().companies,
            [
                CompanyRef { name: "corp.com".into(), domain: "corp.com".into() },
                CompanyRef { name: "vendor.io".into(), domain: "vendor.io".into() },
            ],
        );

        assert!(mgr.person_detail(bob).unwrap().companies.is_empty());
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
                insert_participant(&mgr.conn(), meeting, person);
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
                insert_participant(&mgr.conn(), meeting, person);
            }
        }
        {
            let conn = mgr.conn();
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position, uuid, created_at, updated_at)
                 VALUES (?1, 'k0', 'send recap', ?2, 'open', 0, ?3, 1, 1)",
                rusqlite::params![first, ada, uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position, uuid, created_at, updated_at)
                 VALUES (?1, 'k1', 'old thing', ?2, 'done', 1, ?3, 1, 1)",
                rusqlite::params![first, ada, uuid::Uuid::new_v4().to_string()],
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
            insert_participant(&mgr.conn(), meeting, person);
        }
        mgr.conn()
            .execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, requester_id, status, position, uuid, created_at, updated_at)
                 VALUES (?1, 'k0', 'ada owes', ?2, ?3, 'open', 0, ?4, 1, 1)",
                rusqlite::params![meeting, ada, ben, uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();

        let detail = mgr.person_detail(ada).unwrap();
        assert_eq!(detail.name, "Ada");
        assert_eq!(
            detail.companies,
            [CompanyRef { name: "corp.com".into(), domain: "corp.com".into() }],
        );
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
        insert_participant(&mgr.conn(), meeting, ben);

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
            "search excludes the tombstoned meeting (task 4.2)"
        );
        // FTS rows survive the tombstone for sync; only the search query
        // excludes them, so check the index directly here.
        let conn = mgr.conn();
        assert_eq!(
            fts_count(&conn, "budget"),
            1,
            "FTS index survives the tombstone for sync"
        );
    }

    /// After a delete, every business read path drops the tombstoned meeting:
    /// the list, the detail, search, segment history, the action-item view,
    /// person/company aggregates (task 4.2).
    #[test]
    fn deleted_meeting_disappears_from_every_business_query() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        mgr.add_person_email(ada, "ada@corp.com").unwrap();
        let id = mgr
            .save_meeting(
                "meeting",
                "budget planning",
                0,
                1,
                &[segment("budget talk", 0)],
            )
            .unwrap();
        insert_participant(&mgr.conn(), id, ada);
        mgr.conn()
            .execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position, uuid, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'open', 0, ?5, 1, 1)",
                rusqlite::params![id, "k0", "send recap", ada, uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();

        // Sanity: the live meeting is visible on every path first.
        assert_eq!(mgr.list_meetings().unwrap().len(), 1);
        assert!(mgr.get_meeting(id).unwrap().is_some());
        assert_eq!(mgr.search_meetings("budget").unwrap().len(), 1);
        assert!(load_action_items(&mgr.conn(), id).unwrap().is_some());

        mgr.delete_meeting(id).unwrap();

        assert!(mgr.list_meetings().unwrap().is_empty());
        assert!(mgr.get_meeting(id).unwrap().is_none());
        assert!(mgr.search_meetings("budget").unwrap().is_empty());
        assert!(mgr.meeting_segments_before(id, i64::MAX, 10).unwrap().is_empty());
        assert!(load_action_items(&mgr.conn(), id).unwrap().is_none());
        let person = mgr.person_detail(ada).unwrap();
        assert!(person.meetings.is_empty(), "person meetings drop the tombstone");
        assert!(person.tasks.is_empty(), "person tasks drop the tombstone");
        let company = mgr.company_detail("corp.com").unwrap();
        assert!(company.meetings.is_empty(), "company meetings drop the tombstone");
        assert!(company.tasks.is_empty(), "company tasks drop the tombstone");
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

    /// Full-text search reaches the AI summary, the user note and action items
    /// in addition to the transcript, and each hit carries the ids the UI needs
    /// to jump to it.
    #[test]
    fn search_hits_cover_transcript_summary_note_and_todo() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting(
                "meeting",
                "Weekly sync",
                1000,
                5000,
                &[segment("we discussed the nebula launch", 1200)],
            )
            .unwrap();
        mgr.set_meeting_scratchpad(id, Some("remember the quasar follow-up".into()))
            .unwrap();
        let summary = vec![section("Decisions", "Ship the pulsar build"), section("Risks", "None")];
        mgr.set_meeting_summary(id, &[], &summary).unwrap();
        {
            let conn = mgr.conn();
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, status, position, uuid, created_at, updated_at)
                 VALUES (?1, 'k0', 'send comet recap', 'open', 0, ?2, 1, 1)",
                rusqlite::params![id, uuid::Uuid::new_v4().to_string()],
            )
            .unwrap();
        }

        let transcript = mgr.search_meeting_hits("nebula").unwrap();
        assert_eq!(transcript.len(), 1);
        assert_eq!(transcript[0].meeting.id, id);
        assert_eq!(transcript[0].hits.len(), 1);
        assert_eq!(transcript[0].hits[0].kind, SearchHitKind::Transcript);
        assert!(transcript[0].hits[0].segment_id.is_some());
        assert_eq!(transcript[0].hits[0].start_ms, Some(1200));
        assert!(transcript[0].hits[0].snippet.contains("nebula"));

        let summary_hits = mgr.search_meeting_hits("pulsar").unwrap();
        assert_eq!(summary_hits[0].hits[0].kind, SearchHitKind::Summary);
        assert_eq!(summary_hits[0].hits[0].section_title.as_deref(), Some("Decisions"));
        assert!(summary_hits[0].hits[0].snippet.contains("pulsar"));

        // A section-title match shows the title itself without a duplicate
        // section label.
        let title_hits = mgr.search_meeting_hits("risks").unwrap();
        assert_eq!(title_hits[0].hits[0].kind, SearchHitKind::Summary);
        assert_eq!(title_hits[0].hits[0].snippet, "Risks");
        assert_eq!(title_hits[0].hits[0].section_title, None);

        let note_hits = mgr.search_meeting_hits("quasar").unwrap();
        assert_eq!(note_hits[0].hits[0].kind, SearchHitKind::Note);
        assert!(note_hits[0].hits[0].snippet.contains("quasar"));

        let todo_hits = mgr.search_meeting_hits("comet").unwrap();
        assert_eq!(todo_hits[0].hits[0].kind, SearchHitKind::Todo);
        assert!(todo_hits[0].hits[0].task_id.is_some());
        assert!(todo_hits[0].hits[0].snippet.contains("comet"));
    }

    /// Terms are ANDed across every searchable field of one meeting, and a
    /// title-only match still returns the meeting with no content hits.
    #[test]
    fn search_terms_span_fields_and_title_only_matches_have_no_hits() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting("meeting", "Quarterly Budget", 1, 2, &[segment("roadmap notes", 0)])
            .unwrap();

        let cross_field = mgr.search_meeting_hits("budget roadmap").unwrap();
        assert_eq!(cross_field.len(), 1);
        assert_eq!(cross_field[0].meeting.id, id);
        assert_eq!(cross_field[0].hits.len(), 1);
        assert_eq!(cross_field[0].hits[0].kind, SearchHitKind::Transcript);

        let title_only = mgr.search_meeting_hits("quarterly").unwrap();
        assert_eq!(title_only.len(), 1);
        assert!(title_only[0].hits.is_empty());
    }

    /// Substring matching works inside CJK text too (the FTS tokenizer would
    /// keep a whole run of characters as one token).
    #[test]
    fn search_matches_cjk_substrings() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting("meeting", "周会", 1, 2, &[segment("今天讨论了发布计划", 0)])
            .unwrap();

        let hits = mgr.search_meeting_hits("发布").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].meeting.id, id);
        assert_eq!(hits[0].hits[0].kind, SearchHitKind::Transcript);
        assert!(hits[0].hits[0].snippet.contains("发布计划"));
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

    // ---- Task 2.1: meeting lifecycle & transcription pipeline state ----

    /// (lifecycle, pipeline_state) of one meeting row.
    fn meeting_state(mgr: &StorageManager, id: i64) -> (String, String) {
        mgr.conn()
            .query_row(
                "SELECT lifecycle, pipeline_state FROM meetings WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    /// An empty meeting runs recording -> ended and its pipeline state stays
    /// `none`; creation fills identity, provenance and timestamps.
    #[test]
    fn empty_meeting_keeps_pipeline_none() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "empty", 0).unwrap();
        assert_eq!(meeting_state(&mgr, id), ("recording".into(), "none".into()));
        mgr.complete_meeting(id, 1_000).unwrap();
        assert_eq!(meeting_state(&mgr, id), ("ended".into(), "none".into()));

        let (uuid, origin, recording, updated): (String, String, String, i64) = mgr
            .conn()
            .query_row(
                "SELECT uuid, origin_device_id, recording_device_id, updated_at
                 FROM meetings WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert!(!uuid.is_empty());
        assert_eq!(origin, mgr.device_id());
        assert_eq!(recording, mgr.device_id());
        assert!(updated > 0);
    }

    /// A meeting with only audio (no transcript) is `audio_ready` once its
    /// recording is stored and pending; the audio row itself carries the v1
    /// identity columns.
    #[test]
    fn audio_only_meeting_becomes_audio_ready() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "audio", 0).unwrap();
        mgr.complete_meeting(id, 1_000).unwrap();
        write_recording(&mgr, id, 1_000);
        mgr.mark_audio_ready(id).unwrap();
        assert_eq!(meeting_state(&mgr, id), ("ended".into(), "audio_ready".into()));

        let (uuid, updated): (String, i64) = mgr
            .conn()
            .query_row(
                "SELECT uuid, updated_at FROM listen_audio WHERE meeting_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!uuid.is_empty());
        assert!(updated > 0);
        assert!(mgr.mark_audio_ready(999).is_err());
    }

    /// A partial transcript is kept but never impersonates completion:
    /// failure falls back to `audio_ready` (retryable audio) or `none`
    /// (without), and a meeting with no transcript cannot be marked
    /// transcribed at all.
    #[test]
    fn partial_transcript_never_passes_as_transcribed() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "partial", 0).unwrap();
        mgr.complete_meeting(id, 1_000).unwrap();
        write_recording(&mgr, id, 1_000);
        mgr.start_transcription(id, mgr.device_id()).unwrap();
        assert_eq!(meeting_state(&mgr, id), ("ended".into(), "transcribing".into()));
        mgr.append_meeting_segment(id, &segment("half of it", 0)).unwrap();
        mgr.mark_transcription_failed(id).unwrap();
        assert_eq!(meeting_state(&mgr, id), ("ended".into(), "audio_ready".into()));
        let count: i64 = mgr
            .conn()
            .query_row("SELECT count(*) FROM segments WHERE meeting_id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);

        // Without retryable audio the same failure falls back to `none`.
        let bare = mgr.create_active_meeting("meeting", "bare", 0).unwrap();
        mgr.complete_meeting(bare, 1_000).unwrap();
        mgr.start_transcription(bare, mgr.device_id()).unwrap();
        mgr.mark_transcription_failed(bare).unwrap();
        assert_eq!(meeting_state(&mgr, bare), ("ended".into(), "none".into()));
        assert!(mgr.mark_transcribed(bare, mgr.device_id()).is_err());
    }

    /// The full live flow: recording -> ended, audio -> transcribing ->
    /// transcribed, with the transcription device recorded.
    #[test]
    fn live_flow_ends_and_transcribes_with_device() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "flow", 0).unwrap();
        mgr.append_meeting_segment(id, &segment("hello", 0)).unwrap();
        mgr.complete_meeting(id, 5_000).unwrap();
        write_recording(&mgr, id, 5_000);
        mgr.mark_audio_ready(id).unwrap();
        mgr.start_transcription(id, mgr.device_id()).unwrap();
        mgr.mark_transcribed(id, mgr.device_id()).unwrap();
        assert_eq!(meeting_state(&mgr, id), ("ended".into(), "transcribed".into()));
        let device: String = mgr
            .conn()
            .query_row(
                "SELECT transcription_device_id FROM meetings WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(device, mgr.device_id());
    }

    /// `save_meeting` lands as a finished meeting with identity and
    /// provenance, and every segment row gets its own uuid.
    #[test]
    fn save_meeting_writes_identity_and_ended_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .save_meeting("meeting", "batch", 0, 9_000, &[segment("s1", 0), segment("s2", 2_000)])
            .unwrap();
        assert_eq!(meeting_state(&mgr, id), ("ended".into(), "none".into()));
        let (uuid, origin): (String, String) = mgr
            .conn()
            .query_row(
                "SELECT uuid, origin_device_id FROM meetings WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!uuid.is_empty());
        assert_eq!(origin, mgr.device_id());
        let missing: i64 = mgr
            .conn()
            .query_row(
                "SELECT count(*) FROM segments WHERE meeting_id = ?1 AND uuid IS NULL",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(missing, 0);
    }

    /// The DB layer rejects a transcribing row without a responsible device
    /// (CHECK on the meetings table), on INSERT and UPDATE alike.
    #[test]
    fn transcribing_without_device_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr.create_active_meeting("meeting", "guard", 0).unwrap();
        let update = mgr.conn().execute(
            "UPDATE meetings SET pipeline_state = 'transcribing' WHERE id = ?1",
            [id],
        );
        assert!(update.is_err());
        let insert = mgr.conn().execute(
            "INSERT INTO meetings (mode, title, started_at, uuid, created_at, updated_at,
                lifecycle, pipeline_state)
             VALUES ('meeting', 'bad', 0, 'bad-uuid', 0, 0, 'ended', 'transcribing')",
            [],
        );
        assert!(insert.is_err());
    }

    /// Reopening the database reclaims only this device's stale active rows:
    /// recording falls back to ended (pipeline `none`), transcribing falls
    /// back by available audio while keeping partial results, and another
    /// device's active rows are untouched.
    #[test]
    fn restart_reclaims_only_this_devices_active_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let mgr = StorageManager::open_at(&path).unwrap();

        // Recording, no audio: ends up ended/none.
        let rec = mgr.create_active_meeting("meeting", "rec", 0).unwrap();
        // Transcribing with audio and a partial segment: audio_ready, partial kept.
        let tr = mgr.create_active_meeting("meeting", "tr", 0).unwrap();
        mgr.complete_meeting(tr, 1_000).unwrap();
        write_recording(&mgr, tr, 1_000);
        mgr.start_transcription(tr, mgr.device_id()).unwrap();
        mgr.append_meeting_segment(tr, &segment("partial", 0)).unwrap();
        // Another device's active row must survive the reopen untouched.
        mgr.conn()
            .execute(
                "INSERT INTO devices (device_id, name, last_seen)
                 VALUES ('other-device', 'Other Device', 0)",
                [],
            )
            .unwrap();
        mgr.conn()
            .execute(
                "INSERT INTO meetings (mode, title, started_at, uuid, created_at, updated_at,
                    origin_device_id, recording_device_id, lifecycle, pipeline_state,
                    transcription_device_id)
                 VALUES ('meeting', 'other', 0, 'other-uuid', 0, 0, 'other-device',
                    'other-device', 'recording', 'transcribing', 'other-device')",
                [],
            )
            .unwrap();
        let other = mgr.conn().last_insert_rowid();
        drop(mgr);

        let mgr = StorageManager::open_at(&path).unwrap();
        assert_eq!(meeting_state(&mgr, rec), ("ended".into(), "none".into()));
        assert_eq!(meeting_state(&mgr, tr), ("ended".into(), "audio_ready".into()));
        let kept: i64 = mgr
            .conn()
            .query_row("SELECT count(*) FROM segments WHERE meeting_id = ?1", [tr], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(kept, 1);
        assert_eq!(
            meeting_state(&mgr, other),
            ("recording".into(), "transcribing".into())
        );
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

    /// Conditional correction update (design decision 2): a result lands
    /// only while the meeting exists un-deleted and the row text still
    /// equals the sealed snapshot's text; duplicates, user edits, merges,
    /// deletes and reopened meetings all discard it, while a drifted
    /// speaker attribution or wall-clock span (late voice labels, cluster
    /// merges) still lands. The FTS index follows the UPDATE trigger, a
    /// landing advances the meeting's sync revision while a discard leaves
    /// it untouched, and exactly one copy of the body text exists
    /// afterwards.
    #[test]
    fn correction_updates_only_while_the_text_still_matches() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let speaker = mgr.ensure_speaker("Ada").unwrap();
        let input = SegmentInput {
            speaker_id: Some(speaker),
            ..segment("we use cloud code", 1000)
        };
        let row = mgr.append_meeting_segment(meeting, &input).unwrap();

        // The happy path replaces the text once; a single copy of the body
        // exists afterwards (no original-text cache anywhere).
        let rev_before = revision(&mgr.conn(), meeting);
        let landed = mgr
            .apply_meeting_segment_correction(
                meeting, row, "we use cloud code", "we use Claude Code.",
            )
            .unwrap();
        assert!(landed);
        // A landed correction is a content change: it advances the
        // meeting's sync revision like every other segment write.
        let rev_after = revision(&mgr.conn(), meeting);
        assert_eq!(rev_after.0, rev_before.0 + 1);
        assert!(rev_after.1);
        let detail = mgr.get_meeting(meeting).unwrap().unwrap();
        assert_eq!(detail.segments.len(), 1);
        assert_eq!(detail.segments[0].text, "we use Claude Code.");
        // FTS follows the UPDATE trigger: new words are searchable and the
        // pre-correction ones are gone.
        assert_eq!(mgr.search_meetings("Claude").unwrap().len(), 1);
        assert!(mgr.search_meetings("cloud").unwrap().is_empty());

        // A duplicate delivery is idempotent: the expected text no longer
        // matches, so the second apply reports false and changes nothing.
        let again = mgr
            .apply_meeting_segment_correction(
                meeting, row, "we use cloud code", "we use Claude Code.",
            )
            .unwrap();
        assert!(!again);
        assert_eq!(
            mgr.get_meeting(meeting).unwrap().unwrap().segments[0].text,
            "we use Claude Code."
        );

        // A speaker/time drift on the row (late voice attribution reassigns
        // the speaker and rewrites the wall-clock span) does NOT discard a
        // result: its baseline text is still current, so the correction
        // lands — this is the in-flight attribution race the old snapshot
        // matching used to lose.
        mgr.conn()
            .execute(
                "UPDATE segments SET speaker_id = NULL, start_ms = 55, end_ms = 66 WHERE id = ?1",
                [row],
            )
            .unwrap();
        let drifted = mgr
            .apply_meeting_segment_correction(
                meeting, row, "we use Claude Code.", "we use Claude Code, right?",
            )
            .unwrap();
        assert!(drifted);
        assert_eq!(
            mgr.get_meeting(meeting).unwrap().unwrap().segments[0].text,
            "we use Claude Code, right?"
        );

        // A user edit between request and commit makes the stale result a
        // no-op; the edited text survives untouched.
        mgr.merge_meeting_segment(row, "user edited text", 2000)
            .unwrap();
        let stale = mgr
            .apply_meeting_segment_correction(
                meeting, row, "we use Claude Code, right?", "late model text",
            )
            .unwrap();
        assert!(!stale);
        assert_eq!(
            mgr.get_meeting(meeting).unwrap().unwrap().segments[0].text,
            "user edited text"
        );

        // A deleted row can never be resurrected by a late result; since
        // AUTOINCREMENT ids are never reused, this also covers a meeting
        // deleted and reopened as a new row.
        let other = mgr.create_active_meeting("meeting", "t2", 0).unwrap();
        let doomed = mgr
            .append_meeting_segment(other, &segment("doomed", 0))
            .unwrap();
        mgr.delete_meeting(other).unwrap();
        let other_rev = revision(&mgr.conn(), other);
        let resurrect = mgr
            .apply_meeting_segment_correction(other, doomed, "doomed", "undead")
            .unwrap();
        assert!(!resurrect);
        // The discard leaves the tombstone's frozen revision untouched.
        assert_eq!(revision(&mgr.conn(), other), other_rev);

        // A mismatched meeting also refuses to land.
        let wrong_meeting = mgr
            .apply_meeting_segment_correction(
                meeting + 100, row, "user edited text", "x",
            )
            .unwrap();
        assert!(!wrong_meeting);

        // An injected UPDATE failure aborts atomically: the stored text is
        // unchanged and no partial state exists.
        mgr.conn()
            .execute_batch(
                "CREATE TRIGGER reject_update BEFORE UPDATE ON segments
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        assert!(mgr
            .apply_meeting_segment_correction(
                meeting, row, "user edited text", "never lands",
            )
            .is_err());
        mgr.conn()
            .execute_batch("DROP TRIGGER reject_update")
            .unwrap();
        assert_eq!(
            mgr.get_meeting(meeting).unwrap().unwrap().segments[0].text,
            "user edited text"
        );
    }

    /// Cancelling tombstones the active row; everything already persisted
    /// for it stays behind for sync (task 4.1).
    #[test]
    fn cancel_delete_tombstones_the_active_row_and_keeps_segments() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let id = mgr
            .create_active_meeting("meeting", "t", 0)
            .unwrap();
        mgr.append_meeting_segment(id, &segment("doomed words", 10))
            .unwrap();
        mgr.delete_meeting(id).unwrap();
        let conn = mgr.conn();
        let (deleted, segments): (bool, i64) = conn
            .query_row(
                "SELECT deleted_at IS NOT NULL,
                        (SELECT count(*) FROM segments WHERE meeting_id = meetings.id)
                 FROM meetings WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(deleted, "cancel must tombstone the active row");
        assert_eq!(segments, 1, "persisted segments stay for sync");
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

    /// Reopening an existing populated database is a no-op on its objects:
    /// the history survives a second open (D2/D10).
    #[test]
    fn existing_database_opens_without_rebuilding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("listen.db");
        let meeting_id = {
            let conn = Connection::open(&path).unwrap();
            migrations::run(&conn, dir.path()).unwrap();
            conn.execute(
                "INSERT INTO meetings (uuid, mode, title, started_at, ended_at,
                     created_at, updated_at)
                 VALUES ('m-legacy', 'meeting', 'legacy', 111, 222, 111, 111)",
                [],
            )
            .unwrap();
            let meeting_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO people (uuid, name, created_at, updated_at)
                 VALUES ('p-alice', 'Alice', 111, 111)",
                [],
            )
            .unwrap();
            let person_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO segments (uuid, meeting_id, speaker_id, start_ms, end_ms,
                     text, created_at, updated_at)
                 VALUES ('s-legacy', ?1, ?2, 5, 9, 'legacy words', 111, 111)",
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
                    "INSERT INTO tasks (meeting_id, item_key, text, assignee_cluster_key, position, uuid, created_at, updated_at)
                     VALUES (?1, ?2, 'do the thing', ?3, ?4, ?5, 1, 1)",
                    rusqlite::params![id, item_key, key, position, uuid::Uuid::new_v4().to_string()],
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
        mgr.rename_meeting_speaker(id, "s0", "Ada", None, None).unwrap();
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
                    (meeting_id, item_key, text, assignee_cluster_key, status, position, uuid, created_at, updated_at)
                 VALUES (?1, 'k0', 'send recap', 's0', 'open', 0, ?2, 1, 1)",
                rusqlite::params![id, uuid::Uuid::new_v4().to_string()],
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
                        (meeting_id, item_key, text, assignee_id, requester_id, status, position, uuid, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, 1)",
                    rusqlite::params![id, item_key, text, assignee, requester, status, position,
                        uuid::Uuid::new_v4().to_string()],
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
        mgr.rename_meeting_speaker(a, "s0", "Ada", None, None).unwrap();
        mgr.rename_meeting_speaker(b, "s0", "Ada", None, None).unwrap();
        mgr.rename_speaker(ada, "Ada Lovelace").unwrap();
        assert_eq!(mgr.meeting_speaker(a, "s0").unwrap().name_source.as_deref(), Some("manual"));
        assert_eq!(names(a), ["Ada Lovelace", "Speaker 2"]);
        assert_eq!(names(b), ["Ada Lovelace"]);

        mgr.conn().execute_batch("CREATE TRIGGER reject_update BEFORE UPDATE ON segments
            BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();
        assert!(mgr.rename_meeting_speaker(a, "s1", "Rolled back", None, None).is_err());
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
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_text, status, position, uuid, created_at, updated_at)
                 VALUES (?1, 'k0', 'send recap', 'Alice', 'open', 0, ?2, 1, 1)",
                rusqlite::params![id, uuid::Uuid::new_v4().to_string()],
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

    /// Spaces are `entities(entity_type='folder')` rows: create returns the
    /// row, names are unique, rename keeps the id and delete removes only the
    /// Space.
    #[test]
    fn spaces_create_list_rename_delete() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();

        let team = mgr.create_space("Team").unwrap();
        let projects = mgr.create_space("Projects").unwrap();
        assert_eq!(
            mgr.list_spaces().unwrap(),
            vec![projects.clone(), team.clone()],
            "spaces sort by name",
        );
        // Names are unique, so a duplicate fails instead of silently merging.
        assert!(mgr.create_space("Team").is_err());
        // An empty name is rejected.
        assert!(mgr.create_space("   ").is_err());

        // Rename keeps the id, so filed meetings follow the rename.
        mgr.rename_space(team.id, "Team Standup").unwrap();
        assert!(
            mgr.list_spaces()
                .unwrap()
                .iter()
                .any(|s| s.id == team.id && s.name == "Team Standup"),
        );
        // Renaming onto an existing name fails; an unknown id is an error.
        assert!(mgr.rename_space(team.id, "Projects").is_err());
        assert!(mgr.rename_space(9999, "Nope").is_err());

        mgr.delete_space(projects.id).unwrap();
        assert_eq!(mgr.list_spaces().unwrap().len(), 1);
        assert!(mgr.delete_space(projects.id).is_err(), "deleting twice fails");
    }

    /// Assigning a meeting's Space files it there and surfaces on the list
    /// row; a meeting moves between Spaces and clearing falls back to "My
    /// Notes" (the absence of a Space).
    #[test]
    fn moving_a_meeting_between_spaces_updates_its_folder_id() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let work = mgr.create_space("Work").unwrap();

        mgr.set_meeting_folder(meeting, Some(work.id)).unwrap();
        assert_eq!(mgr.list_meetings().unwrap()[0].folder_id, Some(work.id));

        // A second Space is a valid target, so a meeting can move between them.
        let home = mgr.create_space("Home").unwrap();
        mgr.set_meeting_folder(meeting, Some(home.id)).unwrap();
        assert_eq!(mgr.list_meetings().unwrap()[0].folder_id, Some(home.id));

        // Clearing files it back to "My Notes" (no row).
        mgr.set_meeting_folder(meeting, None).unwrap();
        assert_eq!(mgr.list_meetings().unwrap()[0].folder_id, None);

        // A stale Space id is rejected instead of silently unfiling; an
        // unknown meeting is an error.
        assert!(mgr.set_meeting_folder(meeting, Some(9999)).is_err());
        assert!(mgr.set_meeting_folder(9999, Some(work.id)).is_err());
    }

    /// Deleting a Space nulls `folder_id` on its meetings; the meetings
    /// survive and fall back to "My Notes" instead of being deleted.
    #[test]
    fn deleting_a_space_unfiles_its_meetings_without_deleting_them() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let space = mgr.create_space("Work").unwrap();
        mgr.set_meeting_folder(meeting, Some(space.id)).unwrap();

        mgr.delete_space(space.id).unwrap();

        assert!(mgr.get_meeting(meeting).unwrap().is_some(), "the meeting survives");
        assert_eq!(
            mgr.list_meetings().unwrap()[0].folder_id,
            None,
            "it falls back to My Notes",
        );
    }

    /// One database walks the whole company and Space lifecycle end to end
    /// (task 6.2): a hand-added work email creates and links a company, the
    /// company reads back through the same path the command uses, renaming
    /// keeps its links, and a Space that files a meeting can be deleted
    /// without losing the meeting or the company's derived links.
    #[test]
    fn company_and_space_lifecycles_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();

        // A hand-added work email is enough to create the company, keyed by
        // its non-public domain.
        let ada = mgr.ensure_speaker("Ada").unwrap();
        mgr.add_person_email(ada, "ada@acme.io").unwrap();
        assert_eq!(
            mgr.list_companies()
                .unwrap()
                .iter()
                .map(|c| (c.domain.as_str(), c.name.as_str()))
                .collect::<Vec<_>>(),
            [("acme.io", "acme.io")],
        );

        // A meeting Ada joined shows under the company, read through the same
        // path `get_listen_company` uses.
        let meeting = mgr.create_active_meeting("meeting", "Kickoff", 1_000).unwrap();
        insert_participant(&mgr.conn(), meeting, ada);
        let detail = mgr.company_detail("acme.io").unwrap();
        assert_eq!(detail.people.iter().map(|p| p.id).collect::<Vec<_>>(), [ada]);
        assert_eq!(detail.meetings.iter().map(|m| m.id).collect::<Vec<_>>(), [meeting]);

        // Renaming the company and adding notes persists without dropping the
        // links; the domain is the immutable key.
        mgr.update_company("acme.io", "Acme", Some("key account")).unwrap();
        let detail = mgr.company_detail("acme.io").unwrap();
        assert_eq!((detail.name.as_str(), detail.notes.as_deref()), ("Acme", Some("key account")));
        assert_eq!(detail.domain, "acme.io");
        assert_eq!(detail.people.iter().map(|p| p.id).collect::<Vec<_>>(), [ada]);
        assert_eq!(detail.meetings.iter().map(|m| m.id).collect::<Vec<_>>(), [meeting]);

        // A Space files the meeting; deleting the Space returns it to "My
        // Notes" (folder_id NULL) without losing the meeting.
        let space = mgr.create_space("Work").unwrap();
        mgr.set_meeting_folder(meeting, Some(space.id)).unwrap();
        assert_eq!(mgr.list_meetings().unwrap()[0].folder_id, Some(space.id));
        mgr.delete_space(space.id).unwrap();
        assert!(mgr.get_meeting(meeting).unwrap().is_some(), "the meeting survives");
        assert_eq!(mgr.list_meetings().unwrap()[0].folder_id, None, "it falls back to My Notes");

        // The company's derived links survive the Space churn too.
        let detail = mgr.company_detail("acme.io").unwrap();
        assert_eq!(detail.people.iter().map(|p| p.id).collect::<Vec<_>>(), [ada]);
        assert_eq!(detail.meetings.iter().map(|m| m.id).collect::<Vec<_>>(), [meeting]);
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
    fn delete_meeting_tombstones_children_and_removes_the_audio_file() {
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
        let revision_before: i64 = mgr
            .conn()
            .query_row("SELECT sync_version FROM meetings WHERE id = ?1", [meeting], |row| {
                row.get(0)
            })
            .unwrap();

        mgr.delete_meeting(meeting).unwrap();

        // The recording file and its local cache row go with the meeting…
        assert!(!path.exists(), "the recording file must go with its meeting");
        assert!(mgr.get_audio(meeting).unwrap().is_none());
        let conn = mgr.conn();
        // …while every synced child and the manifest stay, under a stamped
        // tombstone with a bumped revision (task 4.1).
        let (deleted, dirty, revision): (bool, bool, i64) = conn
            .query_row(
                "SELECT deleted_at IS NOT NULL, dirty, sync_version FROM meetings WHERE id = ?1",
                [meeting],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert!(deleted);
        assert!(dirty);
        assert_eq!(revision, revision_before + 1);
        let segments: i64 = conn
            .query_row("SELECT count(*) FROM segments", [], |row| row.get(0))
            .unwrap();
        let highlights: i64 = conn
            .query_row("SELECT count(*) FROM segment_highlights", [], |row| row.get(0))
            .unwrap();
        let files: i64 = conn
            .query_row("SELECT count(*) FROM meeting_files", [], |row| row.get(0))
            .unwrap();
        assert_eq!((segments, highlights, files), (1, 1, 1));
        // The queued removal is consumed as soon as the file is gone.
        let pending: i64 = conn
            .query_row("SELECT count(*) FROM pending_file_deletions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(pending, 0);
    }

    #[test]
    fn delete_meeting_is_idempotent_and_freezes_other_meetings() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (victim, bystander) = {
            let conn = mgr.conn();
            let victim = insert_meeting(&conn, "meeting");
            let bystander = insert_meeting(&conn, "meeting");
            insert_segment(&conn, victim, unknown, "gone");
            insert_segment(&conn, bystander, unknown, "kept");
            (victim, bystander)
        };
        let bystander_before: (i64, bool) = mgr
            .conn()
            .query_row(
                "SELECT sync_version, dirty FROM meetings WHERE id = ?1",
                [bystander],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();

        mgr.delete_meeting(victim).unwrap();
        let frozen: i64 = mgr
            .conn()
            .query_row("SELECT sync_version FROM meetings WHERE id = ?1", [victim], |row| {
                row.get(0)
            })
            .unwrap();

        // Deleting an already-tombstoned meeting is a no-op: the revision
        // the first delete stamped must not move again.
        mgr.delete_meeting(victim).unwrap();
        let (revision, dirty): (i64, bool) = mgr
            .conn()
            .query_row(
                "SELECT sync_version, dirty FROM meetings WHERE id = ?1",
                [victim],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(revision, frozen);
        assert!(dirty, "the tombstone itself stays dirty for sync");

        // An unrelated live meeting keeps its untouched revision.
        let bystander_after: (i64, bool) = mgr
            .conn()
            .query_row(
                "SELECT sync_version, dirty FROM meetings WHERE id = ?1",
                [bystander],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(bystander_after, bystander_before);
        assert!(mgr.get_meeting(bystander).unwrap().is_some());
    }

    #[test]
    fn late_writes_fail_after_tombstone() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };
        mgr.delete_meeting(meeting).unwrap();
        let frozen: (i64, bool) = mgr
            .conn()
            .query_row(
                "SELECT sync_version, dirty FROM meetings WHERE id = ?1",
                [meeting],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();

        // Lifecycle writes fail without touching the tombstone…
        assert!(mgr.set_meeting_title(meeting, "late title").is_err());
        assert!(mgr.complete_meeting(meeting, 2).is_err());
        // …and so do child writes (task 4.1).
        assert!(mgr.append_meeting_segment(meeting, &segment("late", 5)).is_err());

        let after: (i64, bool) = mgr
            .conn()
            .query_row(
                "SELECT sync_version, dirty FROM meetings WHERE id = ?1",
                [meeting],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(after, frozen, "failed writes leave the tombstone frozen");
        let segments: i64 = mgr
            .conn()
            .query_row("SELECT count(*) FROM segments WHERE meeting_id = ?1", [meeting], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(segments, 0, "a failed late write must not add children");
    }

    /// A removal row left behind by a crash between commit and cleanup is
    /// retried on the next open (task 4.1: cleanup retries under the
    /// revision).
    #[test]
    fn pending_file_deletions_retry_on_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("listen.db");
        let mgr = StorageManager::open_at(&db_path).unwrap();
        let unknown = mgr.unknown_speaker_id();
        let (meeting, uuid) = {
            let conn = mgr.conn();
            let meeting = insert_meeting(&conn, "meeting");
            insert_segment(&conn, meeting, unknown, "kept");
            let uuid: String = conn
                .query_row("SELECT uuid FROM meetings WHERE id = ?1", [meeting], |row| row.get(0))
                .unwrap();
            (meeting, uuid)
        };
        let revision: i64 = mgr
            .conn()
            .query_row("SELECT sync_version FROM meetings WHERE id = ?1", [meeting], |row| {
                row.get(0)
            })
            .unwrap();
        let path = write_recording(&mgr, meeting, 1);
        let relative: String = mgr
            .conn()
            .query_row(
                "SELECT relative_path FROM meeting_files WHERE meeting_id = ?1",
                [meeting],
                |row| row.get(0),
            )
            .unwrap();

        // Queue a removal for a file that still exists, the way a crash
        // between the committing transaction and the cleanup pass would.
        mgr.conn()
            .execute(
                "INSERT INTO pending_file_deletions (meeting_uuid, revision, relative_path)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![uuid, revision, relative],
            )
            .unwrap();
        assert!(path.exists());

        // Reopening the same database runs the retry pass: the file goes and
        // the consumed row does not linger.
        drop(mgr);
        let mgr = StorageManager::open_at(&db_path).unwrap();
        assert!(!path.exists(), "the queued removal must be retried on open");
        let pending: i64 = mgr
            .conn()
            .query_row("SELECT count(*) FROM pending_file_deletions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(pending, 0);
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
        let old_baseline = revision(&mgr.conn(), old);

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
        // Retention is a cache sweep too (task 3.4): the pruned meeting's
        // logical manifest, revision triple and visibility stay untouched.
        assert_eq!(
            manifest_rows(&mgr.conn(), old).len(),
            1,
            "the manifest row survives the retention sweep",
        );
        assert_eq!(
            revision(&mgr.conn(), old),
            old_baseline,
            "retention never bumps the revision or dirty flag",
        );
        assert!(
            mgr.list_meetings().unwrap().iter().any(|m| m.id == old),
            "the pruned meeting stays visible",
        );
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

    // --- Task 3.1: the logical file manifest and local availability ---

    /// One manifest row as (uuid, kind, relative_path, size_bytes, sha256).
    fn manifest_rows(conn: &Connection, meeting: i64) -> Vec<(String, String, String, i64, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT uuid, kind, relative_path, size_bytes, sha256
                 FROM meeting_files WHERE meeting_id = ?1 ORDER BY kind",
            )
            .unwrap();
        stmt.query_map([meeting], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    }

    /// Saving a recording files it in the logical manifest with a data-root
    /// relative path and the file's SHA-256 (design: the manifest is written
    /// when a new recording completes).
    /// Re-recording the same meeting updates the row in place, keeping the
    /// manifest UUID stable across re-recordings.
    #[test]
    fn saving_a_recording_writes_and_reuses_its_manifest_row() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };
        let path = write_recording(&mgr, meeting, 1);

        let expected_sha = format!("{:x}", sha2::Sha256::digest(b"fLaC"));
        let rows = manifest_rows(&mgr.conn(), meeting);
        assert_eq!(rows.len(), 1, "one recording, one manifest row");
        assert_eq!(
            rows[0].1,
            "recording",
            "the row is tagged as the playable recording",
        );
        assert_eq!(
            rows[0].2,
            format!("listen_audio/meeting-{meeting}.flac"),
            "the manifest stores the data-root relative reference",
        );
        assert_eq!((rows[0].3, rows[0].4.as_str()), (4, expected_sha.as_str()));

        // Re-recording keeps the manifest identity: only the file facts move.
        let uuid = rows[0].0.clone();
        std::fs::write(&path, b"fLaCfLaC").unwrap();
        mgr.save_audio(&AudioRecording {
            meeting_id: meeting,
            path: path.to_string_lossy().into_owned(),
            codec: "flac".to_string(),
            sample_rate: 16_000,
            channels: 1,
            duration_ms: 2_000,
            bytes: 8,
            created_at: 1,
        })
        .unwrap();
        let rows = manifest_rows(&mgr.conn(), meeting);
        assert_eq!(rows.len(), 1, "no duplicate row on re-recording");
        assert_eq!(rows[0].0, uuid, "the manifest UUID survives re-recording");
        assert_eq!(rows[0].3, 8, "size tracks the new file");
    }

    /// An attachment save is recorded in the manifest with its relative
    /// reference and MIME type, and marks the meeting changed (design:
    /// manifest rows are written on attachment save).
    #[test]
    fn saving_an_attachment_writes_its_manifest_row() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };

        mgr.save_attachment_manifest(
            meeting,
            "attachments/meeting-1/uuid.png",
            64,
            "abc123",
            "image/png",
        )
        .unwrap();

        let rows = manifest_rows(&mgr.conn(), meeting);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].1.as_str(), rows[0].2.as_str()),
            ("attachment", "attachments/meeting-1/uuid.png"),
        );
        assert_eq!((rows[0].3, rows[0].4.as_str()), (64, "abc123"));
        assert!(
            revision(&mgr.conn(), meeting).1,
            "the attachment save marks the meeting dirty",
        );
        // A meeting that no longer exists is refused, not silently dropped.
        assert!(mgr.save_attachment_manifest(9999, "x.png", 1, "h", "image/png").is_err());
    }

    /// Evicting a recording (delete_audio) is a cache-only operation: the
    /// local file and its playback entry go, while the logical manifest row,
    /// the revision triple, `dirty` and the meeting's visibility all stay
    /// untouched (design: audio-only eviction never clears the logical file,
    /// task 3.4).
    #[test]
    fn deleting_audio_keeps_the_manifest_row() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };
        write_recording(&mgr, meeting, 1);
        assert_eq!(manifest_rows(&mgr.conn(), meeting).len(), 1);
        let baseline = revision(&mgr.conn(), meeting);

        mgr.delete_audio(meeting).unwrap();

        assert!(
            mgr.get_audio(meeting).unwrap().is_none(),
            "the cache row is gone",
        );
        assert_eq!(
            manifest_rows(&mgr.conn(), meeting).len(),
            1,
            "the manifest row survives the eviction",
        );
        assert_eq!(
            revision(&mgr.conn(), meeting),
            baseline,
            "a cache eviction never bumps the revision or dirty flag",
        );
        assert!(
            mgr.list_meetings().unwrap().iter().any(|m| m.id == meeting),
            "the meeting stays visible",
        );
        let deleted_at: Option<i64> = mgr
            .conn()
            .query_row("SELECT deleted_at FROM meetings WHERE id = ?1", [meeting], |r| r.get(0))
            .unwrap();
        assert!(deleted_at.is_none(), "no tombstone for a cache eviction");
    }

    /// Deleting a meeting keeps its manifest rows for sync; the tombstone,
    /// not a cascade, is what marks the meeting gone (task 4.1).
    #[test]
    fn deleting_a_meeting_keeps_its_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };
        write_recording(&mgr, meeting, 1);
        mgr.save_attachment_manifest(meeting, "attachments/meeting-1/uuid.png", 64, "abc123", "image/png")
            .unwrap();
        assert_eq!(manifest_rows(&mgr.conn(), meeting).len(), 2);

        mgr.delete_meeting(meeting).unwrap();

        assert_eq!(
            manifest_rows(&mgr.conn(), meeting).len(),
            2,
            "the meeting's manifest rows stay for sync",
        );
    }

    /// A stored path that went stale (e.g. a moved data dir) falls back to
    /// the legacy `meeting-{id}.flac` name for playback (design: the legacy
    /// recording name stays playable), without rewriting the stored row.
    #[test]
    fn a_stale_stored_path_falls_back_to_the_legacy_name() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = {
            let conn = mgr.conn();
            insert_meeting(&conn, "meeting")
        };
        let path = write_recording(&mgr, meeting, 1);
        // The row still points where the file no longer is.
        mgr.conn()
            .execute(
                "UPDATE listen_audio SET path = ?1",
                rusqlite::params![
                    dir.path()
                        .join("gone")
                        .join(format!("meeting-{meeting}.flac"))
                        .to_string_lossy()
                ],
            )
            .unwrap();

        let audio = mgr.get_audio(meeting).unwrap().expect("the legacy file plays");
        assert_eq!(audio.path, path.to_string_lossy().into_owned());
        // The probe is read-only: the stored (stale) path stays in the DB.
        let stored: String = mgr
            .conn()
            .query_row("SELECT path FROM listen_audio WHERE meeting_id = ?1", [meeting], |r| r.get(0))
            .unwrap();
        assert!(stored.contains("gone"), "the stale stored path stays untouched");
    }

    // --- Task 2.2: transactional revision tracking on every write path ---

    /// Read one meeting's revision triple: (sync_version, dirty, remote_version).
    fn revision(conn: &Connection, id: i64) -> (i64, bool, Option<String>) {
        conn.query_row(
            "SELECT sync_version, dirty, remote_version FROM meetings WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0, row.get(2)?)),
        )
        .unwrap()
    }

    /// Seed one AI-owned action item directly; tasks arrive through the
    /// pipeline, never through an app-side create API.
    fn insert_task(conn: &Connection, meeting: i64, key: &str, text: &str) -> i64 {
        conn.execute(
            "INSERT INTO tasks (meeting_id, item_key, text, status, position, uuid, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'open', 0, ?4, 1, 1)",
            rusqlite::params![meeting, key, text, uuid::Uuid::new_v4().to_string()],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    /// Every content write — title, notes, summary, tasks, transcript, merge,
    /// highlight, attachment and speaker — bumps the revision exactly once,
    /// marks the row dirty and never touches `remote_version` (task 2.2).
    #[test]
    fn content_writes_bump_the_revision_once_and_keep_remote_version_null() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let row = mgr.append_meeting_segment(meeting, &segment("hello", 0)).unwrap();
        {
            let conn = mgr.conn();
            insert_segment(&conn, meeting, ada, "ada speaks");
            insert_task(&conn, meeting, "k0", "send recap");
        }
        let task = mgr
            .get_meeting(meeting)
            .unwrap()
            .unwrap()
            .action_items
            .expect("seeded task")
            [0]
            .id;

        // Setup already bumped once (the segment append); each write below
        // must raise the version by exactly one from there.
        let mut version = revision(&mgr.conn(), meeting).0;
        let bump = |version: &mut i64, mgr: &StorageManager, meeting: i64| {
            *version += 1;
            let (sync, dirty, remote) = revision(&mgr.conn(), meeting);
            assert_eq!(sync, *version, "exactly one bump per write");
            assert!(dirty, "every write marks the row for the sync queue");
            assert_eq!(remote, None, "remote_version is only written by a sync engine");
        };

        mgr.set_meeting_title(meeting, "Sprint").unwrap();
        bump(&mut version, &mgr, meeting);
        mgr.set_meeting_scratchpad(meeting, Some("notes".to_string())).unwrap();
        bump(&mut version, &mgr, meeting);
        assert!(mgr
            .set_meeting_summary(
                meeting,
                &[],
                &[SummarySection { title: "Decisions".into(), content: "Ship".into() }],
            )
            .unwrap());
        bump(&mut version, &mgr, meeting);
        mgr.set_task_text(task, "send the recap").unwrap();
        bump(&mut version, &mgr, meeting);
        mgr.set_task_status(task, true).unwrap();
        bump(&mut version, &mgr, meeting);
        mgr.set_task_assignee(task, Some(ada)).unwrap();
        bump(&mut version, &mgr, meeting);
        mgr.merge_meeting_segment(row, "hello there", 2_000).unwrap();
        bump(&mut version, &mgr, meeting);
        mgr.set_segment_highlight(row, true, 1).unwrap();
        bump(&mut version, &mgr, meeting);
        write_recording(&mgr, meeting, 1);
        bump(&mut version, &mgr, meeting);
        mgr.rename_speaker(ada, "Ada Lovelace").unwrap();
        bump(&mut version, &mgr, meeting);
        mgr.delete_speaker(ada).unwrap();
        bump(&mut version, &mgr, meeting);
    }

    /// Replaying a value that is already stored writes nothing, so the
    /// revision stays where the first write left it (no change writes
    /// nothing, task 2.2).
    #[test]
    fn same_value_replays_do_not_bump_the_revision() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let row = mgr.append_meeting_segment(meeting, &segment("hello", 0)).unwrap();
        let task = {
            let conn = mgr.conn();
            insert_task(&conn, meeting, "k0", "send recap")
        };
        mgr.set_meeting_title(meeting, "Sprint").unwrap();
        mgr.set_meeting_scratchpad(meeting, Some("notes".to_string())).unwrap();
        let sections = &[SummarySection { title: "Decisions".into(), content: "Ship".into() }];
        mgr.set_meeting_summary(meeting, &[], sections).unwrap();
        mgr.set_task_status(task, true).unwrap();
        mgr.set_segment_highlight(row, true, 1).unwrap();
        let baseline = revision(&mgr.conn(), meeting).0;

        // Every replay below must be a silent no-op.
        mgr.set_meeting_title(meeting, "Sprint").unwrap();
        mgr.set_meeting_scratchpad(meeting, Some("notes".to_string())).unwrap();
        assert!(!mgr.set_meeting_summary(meeting, sections, sections).unwrap());
        mgr.set_task_status(task, true).unwrap();
        mgr.set_segment_highlight(row, true, 9).unwrap();

        assert_eq!(revision(&mgr.conn(), meeting).0, baseline);
    }

    /// Attributing a batch of transcript lines to one speaker lands as one
    /// revision bump, not one per line (task 2.2).
    #[test]
    fn a_batch_assignment_bumps_the_revision_once() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        let rows: Vec<i64> = ["a", "b", "c"]
            .iter()
            .map(|text| mgr.append_meeting_segment(meeting, &segment(text, 0)).unwrap())
            .collect();
        let baseline = revision(&mgr.conn(), meeting).0;

        mgr.assign_segments_speaker(meeting, &rows, "Ada", None).unwrap();

        assert_eq!(revision(&mgr.conn(), meeting).0, baseline + 1);
    }

    /// A failed transaction rolls the revision back with the rest of the
    /// write: no version that never landed is ever visible.
    #[test]
    fn a_rolled_back_write_leaves_the_revision_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let meeting = mgr.create_active_meeting("meeting", "t", 0).unwrap();
        mgr.set_meeting_title(meeting, "Kept").unwrap();
        let baseline = revision(&mgr.conn(), meeting);

        let error = mgr
            .transaction(|tx| -> anyhow::Result<()> {
                bump_meeting_revision(tx, meeting)?;
                tx.execute(
                    "UPDATE meetings SET title = 'Ghost' WHERE id = ?1",
                    [meeting],
                )?;
                anyhow::bail!("boom")
            })
            .unwrap_err();

        assert!(error.to_string().contains("boom"));
        let conn = mgr.conn();
        assert_eq!(revision(&conn, meeting), baseline, "rollback undoes the bump");
        assert_eq!(
            conn.query_row("SELECT title FROM meetings WHERE id = ?1", [meeting], |r| r.get::<_, String>(0))
                .unwrap(),
            "Kept"
        );
    }

    /// Folding one person into another bumps every meeting either of them
    /// appeared in, and leaves unrelated meetings alone (cross-meeting, task
    /// 2.2).
    #[test]
    fn merge_speakers_bumps_every_meeting_both_speakers_touch() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = StorageManager::open_at(&dir.path().join("listen.db")).unwrap();
        let ada = mgr.ensure_speaker("Ada").unwrap();
        let ben = mgr.ensure_speaker("Ben").unwrap();
        let carol = mgr.ensure_speaker("Carol").unwrap();
        let (first, both, unrelated) = {
            let conn = mgr.conn();
            let first = insert_meeting(&conn, "meeting");
            let both = insert_meeting(&conn, "meeting");
            let unrelated = insert_meeting(&conn, "meeting");
            insert_segment(&conn, first, ada, "ada only here");
            insert_segment(&conn, both, ada, "ada was here");
            insert_segment(&conn, both, ben, "ben was here");
            insert_segment(&conn, unrelated, carol, "carol only here");
            (first, both, unrelated)
        };
        // Read the two revisions one statement at a time: each `mgr.conn()`
        // guard lives until the end of the statement, so combining two calls
        // in one expression would deadlock the non-reentrant mutex.
        let before_first = revision(&mgr.conn(), first).0;
        let before_both = revision(&mgr.conn(), both).0;

        mgr.merge_speakers(ada, ben).unwrap();

        let conn = mgr.conn();
        assert_eq!(revision(&conn, first).0, before_first + 1);
        assert_eq!(revision(&conn, both).0, before_both + 1);
        assert_eq!(revision(&conn, unrelated).0, 1, "an untouched meeting keeps its version");
        for id in [first, both, unrelated] {
            let (_, _, remote) = revision(&conn, id);
            assert_eq!(remote, None);
        }
    }
}
