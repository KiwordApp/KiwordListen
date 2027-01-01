// kiword-listen-mcp-server: Local MCP Server for kiword Listen (FR-13~15).
//
// A standalone "MCP stdio <-> SQLite" bridge launched by MCP clients. It
// shares no code with handy_core and opens `listen.db` with a busy timeout so
// concurrent main-app writes are never lost. Fourteen tools are exposed:
//
// Onboarding (2):
// - `get_app_status`: installation state (ready, app_missing, db_missing or
//   schema_old) plus the winget command and download links
// - `install_listen`: starts the winget install on Windows when available or
//   opens the download page; only acts on an explicit user-approved tool call
//
// Read (10):
// - `get_live_transcript`: segments from the meeting in progress, or from
//   the last N minutes (default 10) of completed meetings
// - `get_active_participants`: speakers heard in the meeting in progress, each
//   with its resolved personId (`null` when the speaker is not linked to a
//   person)
// - `list_meetings`: paginated meeting index with date/status/mode filters
// - `search_people`: find people by name or email with company context
// - `search_meetings`: FTS5 transcript search plus scratchpad/summary
//   keyword search with short excerpts
// - `get_meeting_overview`: metadata, attendees, AI summary, action items
//   and the user scratchpad (never the raw transcript)
// - `get_transcript_segment`: filtered transcript slices with wall-clock times
// - `list_action_items`: action items across meetings, filtered by
//   assignee/requester/status/date
// - `get_person`: one person's name and email identifiers, companies, recent
//   meetings, open action items and frequent co-attendees (never phone,
//   WeChat or voiceprint data)
// - `get_company`: one company's display name, email domain, notes, its
//   derived people, its meetings and its open action items
//
// Write (2, reserved for the AI agent workflow):
// - `write_meeting_summary`: replace the whole `enhanced_summary` JSON
// - `write_meeting_action_items`: upsert the meeting's rows in the `tasks`
//   table by `item_key`, keeping each item's id stable across writes (D6)

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use rmcp::{
    ErrorData as McpError, ServerHandler, ServiceExt,
    handler::server::wrapper::Parameters,
    model::{
        CallToolResult, ContentBlock, Implementation, ProtocolVersion, ServerCapabilities,
        ServerConfig,
    },
    schemars, tool, tool_handler, tool_router,
    transport::stdio,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params_from_iter};

/// Default query window for `get_live_transcript` (FR-13).
const DEFAULT_MINUTES: i64 = 10;
/// Default page size of `list_meetings`.
const DEFAULT_LIST_LIMIT: i64 = 10;
/// Default result count of `search_meetings`.
const DEFAULT_SEARCH_LIMIT: i64 = 5;
/// Default page size of `list_action_items`.
const DEFAULT_ACTION_ITEMS_LIMIT: i64 = 50;
/// Hard cap of `list_action_items`, so a long backlog cannot flood the model.
const MAX_ACTION_ITEMS: i64 = 200;
/// How many recent meetings `get_person` reports.
const PERSON_MEETING_LIMIT: i64 = 5;
/// How many frequent co-attendees `get_person` reports.
const PERSON_COOCCURRENCE_LIMIT: i64 = 5;
/// Cap on the open action items `get_person` reports.
const PERSON_TASK_LIMIT: i64 = 50;
/// How many people `get_company` reports for one company.
const COMPANY_PEOPLE_LIMIT: i64 = 50;
/// Hard cap so a chatty meeting cannot flood the model context.
const MAX_SEGMENTS: i64 = 500;
/// One day in milliseconds, for inclusive "YYYY-MM-DD" end bounds.
const MS_PER_DAY: i64 = 86_400_000;
/// Concurrent readers must not fail mid-write in the main app (P5).
const BUSY_TIMEOUT_MS: u64 = 5000;
/// Install-location identifier of the main Listen app (tauri.conf.json). The
/// data dir is `%APPDATA%\<identifier>` (Windows) / `~/.config/<identifier>`,
/// so this must match the app's bundle identifier or the default DB lookup
/// misses the real `listen.db`.
const APP_IDENTIFIER: &str = "app.kiword.listen";
/// Product site with the download entry point.
const WEBSITE_URL: &str = "https://www.kiword.app/listen";
/// Latest signed Windows installer.
const DOWNLOAD_URL: &str = "https://github.com/KiwordApp/KiwordListen/releases/latest";
/// Source repository.
const REPOSITORY_URL: &str = "https://github.com/KiwordApp/KiwordListen";
/// One-command install used by every onboarding surface.
const INSTALL_COMMAND: &str = "winget install --id Kiword.Listen -e";
/// Overrides the default `%LOCALAPPDATA%\Listen` app directory (tests and
/// portable installs).
const APP_DIR_ENV: &str = "KIWORD_LISTEN_APP_DIR";
/// Install directory of the desktop app (README default install folder).
const APP_DIR_NAME: &str = "Listen";

/// Installation readiness reported by `get_app_status` and tool errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    Ready,
    AppMissing,
    DbMissing,
    SchemaOld,
}

/// Structured onboarding payload: quoted by agents as-is, so every install
/// path lives in one place.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallGuidance {
    state: InstallState,
    message: String,
    install_command: &'static str,
    download_url: &'static str,
    website_url: &'static str,
    repository_url: &'static str,
    app_dir: String,
    db_path: String,
}

/// How `install_listen` starts the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    Auto,
    Download,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct InstallListenRequest {
    /// `auto` (default) tries winget on Windows and falls back to the download
    /// page; `download` opens the product site directly.
    pub method: Option<InstallMethod>,
}

/// Chosen install path; serialized as `winget` or `download-page`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum InstallVia {
    Winget,
    DownloadPage,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TranscriptRequest {
    /// How many minutes back to include; defaults to 10.
    pub minutes: Option<i64>,
}

/// Lifecycle filter for `list_meetings`; invalid values are rejected by the
/// MCP layer during parameter deserialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MeetingStatusFilter {
    Completed,
    Live,
    All,
}

/// A person reference for filtering: a numeric id or a string that resolves via
/// the person's name or one of its identifiers (a name variant or an email).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum PersonRef {
    Id(i64),
    Name(String),
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ListMeetingsRequest {
    /// Inclusive lower bound on started_at as "YYYY-MM-DD" (local midnight).
    pub start_date: Option<String>,
    /// Inclusive upper bound as "YYYY-MM-DD" (the whole day counts).
    pub end_date: Option<String>,
    /// Lifecycle filter; defaults to All.
    pub status: Option<MeetingStatusFilter>,
    /// Exact mode match (meeting/dictation/lecture); defaults to excluding
    /// dictation rows.
    pub mode: Option<String>,
    /// Only meetings filed in this folder.
    pub folder_id: Option<i64>,
    /// Only meetings this person took part in (id, or a name/email that resolves
    /// to exactly one person). Silently present attendees count too.
    pub person: Option<PersonRef>,
    /// Page size, clamped to 1..=100; defaults to 10.
    pub limit: Option<i64>,
    /// Zero-based row offset.
    pub offset: Option<i64>,
}

/// Completion filter for `list_action_items`; `all` disables the filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ActionItemStatusFilter {
    Open,
    Done,
    All,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ListActionItemsRequest {
    /// Only items assigned to this person (id, or a name/email that resolves
    /// to exactly one person).
    pub assignee: Option<PersonRef>,
    /// Only items requested by this person (same resolution as `assignee`).
    pub requester: Option<PersonRef>,
    /// Completion filter; defaults to open.
    pub status: Option<ActionItemStatusFilter>,
    /// Only items whose meeting started on or after this "YYYY-MM-DD" day.
    pub since: Option<String>,
    /// Max results, clamped to 1..=200; defaults to 50.
    pub limit: Option<i64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct PersonOverviewRequest {
    /// Person id, or a name/email that resolves to exactly one person.
    pub person: PersonRef,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SearchPeopleRequest {
    /// Case-insensitive substring matched against current names, name aliases
    /// and emails. An empty query returns every person.
    pub query: String,
    /// Max results, clamped to 1..=100; defaults to 20.
    pub limit: Option<i64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct CompanyOverviewRequest {
    /// Company email domain (case-insensitive) or its display name.
    pub company: String,
}

/// Which column `search_meetings` looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchScope {
    Transcripts,
    Scratchpad,
    Summary,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct SearchMeetingsRequest {
    /// Free-text query; multiple words become an FTS AND phrase query.
    pub query: String,
    /// Defaults to Transcripts (FTS5); Scratchpad/Summary use LIKE excerpts.
    pub scope: Option<SearchScope>,
    /// Max results, at least 1; defaults to 5.
    pub limit: Option<i64>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct OverviewRequest {
    /// Meeting row id.
    pub meeting_id: i64,
}

/// Half-open absolute time filter in epoch milliseconds (wall-clock).
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TimeRange {
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TranscriptSegmentRequest {
    /// Meeting row id.
    pub meeting_id: i64,
    /// Case-insensitive LIKE filter on the resolved speaker name.
    pub speaker_name: Option<String>,
    /// Absolute wall-clock window (epoch ms); overlapping segments match.
    pub time_range: Option<TimeRange>,
    /// Case-insensitive LIKE filter on the segment text.
    pub keyword: Option<String>,
}

/// One AI-authored summary block stored inside `enhanced_summary`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SummarySection {
    pub title: String,
    pub content: String,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WriteSummaryRequest {
    pub meeting_id: i64,
    /// Whole replacement; an empty array clears the stored summary (NULL).
    pub sections: Vec<SummarySection>,
}

/// One action item in a write request. A row points at a person (resolved
/// from `assignee` / `requester`) or at a voice cluster of this meeting when
/// the text is exactly `Speaker N`; the raw text is kept as a fallback when
/// the value is a name that matches nobody or several people. A numeric id
/// selects one person exactly; an unknown id rejects the whole write.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct ActionItem {
    pub task: String,
    /// Person id, a name that resolves to exactly one person, or `Speaker N`
    /// for a voice cluster of this meeting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<PersonRef>,
    /// Multiple assignees for one task; each becomes its own row (D6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<PersonRef>>,
    /// Person id or a name that resolves to exactly one person, or `Speaker N`
    /// for a voice cluster of this meeting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<PersonRef>,
    /// ISO date ("YYYY-MM-DD") the task is due.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    pub status: ActionItemStatus,
}

/// Completion state of an action item; a status outside these two is a
/// client parameter error, so invalid input never reaches the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ActionItemStatus {
    Open,
    Done,
}

impl ActionItemStatus {
    fn as_str(self) -> &'static str {
        match self {
            ActionItemStatus::Open => "open",
            ActionItemStatus::Done => "done",
        }
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WriteActionItemsRequest {
    pub meeting_id: i64,
    /// The meeting's action items as they now stand; an empty array clears
    /// them all. Items are upserted by identity, so ids stay stable.
    pub items: Vec<ActionItem>,
}

#[derive(Clone)]
pub struct ListenServer {
    db_path: PathBuf,
    app_dir: PathBuf,
}

#[tool_router]
impl ListenServer {
    pub fn new(db_path: PathBuf) -> Self {
        Self::with_app_dir(db_path, default_app_dir())
    }

    fn with_app_dir(db_path: PathBuf, app_dir: PathBuf) -> Self {
        Self { db_path, app_dir }
    }

    /// Open `listen.db` read-write with a busy timeout, so read tools never
    /// fail mid-write of the main app and write tools never corrupt its data.
    /// A missing database is an explicit structured error, never a hang or a
    /// silent empty result (FR-16 AC).
    fn open_db(&self) -> Result<Connection, McpError> {
        let state = detect_install_state(&self.db_path, &self.app_dir);
        if state != InstallState::Ready {
            let guidance = install_guidance(state, &self.db_path, &self.app_dir);
            return Err(McpError::internal_error(
                match serde_json::to_string(&guidance) {
                    Ok(json) => json,
                    Err(_) => guidance.message,
                },
                None,
            ));
        }
        let flags =
            OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.db_path, flags)
            .map_err(|e| McpError::internal_error(format!("failed to open listen.db: {e}"), None))?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
            .map_err(|e| McpError::internal_error(format!("set busy timeout failed: {e}"), None))?;
        // The standalone server can open an older app's database before migration.
        let has_view: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='resolved_listen_segments')",
            [], |row| row.get(0),
        ).map_err(query_err)?;
        if !has_view {
            conn.execute_batch("CREATE TEMP VIEW resolved_listen_segments AS
                SELECT s.*, p.name AS speaker_name, s.speaker_label AS legacy_label
                FROM segments s LEFT JOIN people p ON p.id=s.speaker_id").map_err(query_err)?;
        }
        Ok(conn)
    }

    #[tool(
        description = "Report whether the Kiword Listen desktop app and its listen.db are \
                       installed and ready. Returns state (ready | app_missing | db_missing | \
                       schema_old) plus installCommand, downloadUrl, websiteUrl and \
                       repositoryUrl so you can guide or start an installation. Call this \
                       first when another tool reports app_missing or db_missing."
    )]
    fn get_app_status(&self) -> Result<CallToolResult, McpError> {
        let state = detect_install_state(&self.db_path, &self.app_dir);
        let guidance = install_guidance(state, &self.db_path, &self.app_dir);
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&guidance).map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Start installing the Kiword Listen desktop app for the user. On Windows \
                       this runs `winget install --id Kiword.Listen -e` detached when winget \
                       is available; otherwise, or with method='download', it opens the \
                       download page in the default browser. Call it only when the user asks \
                       to install. The call returns immediately with {started, via, \
                       nextSteps}; after the user installs and opens Kiword Listen once, retry \
                       the original tool call on the same connection."
    )]
    fn install_listen(
        &self,
        Parameters(req): Parameters<InstallListenRequest>,
    ) -> Result<CallToolResult, McpError> {
        let method = req.method.unwrap_or(InstallMethod::Auto);
        let planned = plan_install(method, cfg!(windows), winget_available());
        let (via, started, failure) = match planned {
            InstallVia::Winget => match spawn_winget_install() {
                Ok(()) => (InstallVia::Winget, true, None),
                Err(winget_err) => match open_download_page() {
                    Ok(()) => (
                        InstallVia::DownloadPage,
                        true,
                        Some(format!("winget could not start ({winget_err}); opened the download page instead")),
                    ),
                    Err(page_err) => (
                        InstallVia::DownloadPage,
                        false,
                        Some(format!(
                            "winget could not start ({winget_err}) and opening the download page failed ({page_err})"
                        )),
                    ),
                },
            },
            InstallVia::DownloadPage => match open_download_page() {
                Ok(()) => (InstallVia::DownloadPage, true, None),
                Err(page_err) => (
                    InstallVia::DownloadPage,
                    false,
                    Some(format!("opening the download page failed ({page_err})")),
                ),
            },
        };
        let result = install_result(via, started, failure.as_deref());
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&result).map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Get the live transcript of the most recent kiword Listen meeting: \
                       attributed segments from the meeting in progress, or from the last N \
                       minutes (default 10) of completed meetings. Each segment carries the \
                       speaker label (joint attribution when two people spoke at once), \
                       start/end times in epoch milliseconds, and an is_overlapping flag. \
                       meetingInProgress is true only while a Meeting is active."
    )]
    fn get_live_transcript(
        &self,
        Parameters(req): Parameters<TranscriptRequest>,
    ) -> Result<CallToolResult, McpError> {
        let minutes = req.minutes.unwrap_or(DEFAULT_MINUTES).max(1);
        let cutoff_ms = now_ms() - minutes * 60_000;
        let conn = self.open_db()?;
        let active_meeting = find_active_meeting(&conn).map_err(query_err)?;

        // Live content of the meeting in progress: its whole current timeline
        // is "recent" regardless of how long the meeting has run (FR-13); the
        // segment cap still applies. Without an active Meeting, fall back to
        // recent completed Meeting segments inside the requested window.
        let segments: Vec<serde_json::Value> = match active_meeting {
            Some(meeting_id) => {
                let mut stmt = conn.prepare(SQL_ACTIVE_SEGMENTS).map_err(query_err)?;
                collect_segments(&mut stmt, rusqlite::params![meeting_id, MAX_SEGMENTS])?
            }
            None => {
                let mut stmt = conn.prepare(SQL_RECENT_SEGMENTS).map_err(query_err)?;
                collect_segments(&mut stmt, rusqlite::params![cutoff_ms, MAX_SEGMENTS])?
            }
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "meetingInProgress": active_meeting.is_some(),
                "minutes": minutes,
                "segments": segments,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "List the participants kiword Listen has heard in the meeting currently \
                       in progress, each with the personId it resolves to (`null` when the \
                       speaker is not linked to a person) for a follow-up get_person call. \
                       Returns meetingInProgress=false when no Meeting is active; an active \
                       Meeting with no speech yet returns an empty roster."
    )]
    fn get_active_participants(&self) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;

        // Only a Meeting in progress counts; dictation/lecture rows never do.
        let active_meeting = find_active_meeting(&conn).map_err(query_err)?;

        let participants: Vec<serde_json::Value> = match active_meeting {
            None => Vec::new(),
            Some(meeting_id) => {
                let mut stmt = conn.prepare(HEARD_SPEAKERS_SQL).map_err(query_err)?;
                let rows = stmt
                    .query_map(rusqlite::params![meeting_id], |row| {
                        Ok(serde_json::json!({
                            "name": row.get::<_, String>(0)?,
                            "personId": row.get::<_, Option<i64>>(1)?,
                        }))
                    })
                    .map_err(query_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(query_err)?;
                rows
            }
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "meetingInProgress": active_meeting.is_some(),
                "participants": participants,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "List kiword Listen meetings, newest first, with segment counts and a \
                       hasSummary flag. Filter by date range, lifecycle status (completed/live/\
                       all), exact mode, folder, or participant (person = id, name or email); \
                       paginate with limit (default 10, max 100) and offset. Dictation rows are \
                       excluded unless mode='dictation'."
    )]
    fn list_meetings(
        &self,
        Parameters(req): Parameters<ListMeetingsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;
        // "YYYY-MM-DD" is parsed via chrono; end_date includes its whole day.
        let start_ms = req.start_date.as_deref().map(parse_date_to_ms).transpose()?;
        let end_exclusive_ms = req
            .end_date
            .as_deref()
            .map(|d| parse_date_to_ms(d).map(|ms| ms + MS_PER_DAY))
            .transpose()?;

        let mut clauses: Vec<String> = Vec::new();
        let mut params: Vec<SqlValue> = Vec::new();
        // Tombstoned meetings drop out of every listing.
        clauses.push("m.deleted_at IS NULL".into());
        match req.status.unwrap_or(MeetingStatusFilter::All) {
            MeetingStatusFilter::Completed => clauses.push("m.ended_at IS NOT NULL".into()),
            MeetingStatusFilter::Live => clauses.push("m.ended_at IS NULL".into()),
            MeetingStatusFilter::All => {}
        }
        match req.mode {
            Some(mode) => {
                clauses.push(format!("m.mode = ?{}", params.len() + 1));
                params.push(SqlValue::Text(mode));
            }
            None => clauses.push("m.mode != 'dictation'".into()),
        }
        if let Some(start) = start_ms {
            clauses.push(format!("m.started_at >= ?{}", params.len() + 1));
            params.push(SqlValue::Integer(start));
        }
        if let Some(end) = end_exclusive_ms {
            clauses.push(format!("m.started_at < ?{}", params.len() + 1));
            params.push(SqlValue::Integer(end));
        }
        if let Some(folder) = req.folder_id {
            clauses.push(format!("m.folder_id = ?{}", params.len() + 1));
            params.push(SqlValue::Integer(folder));
        }
        if let Some(person) = &req.person {
            // A meeting counts when the person has a participation record, even if silent.
            let person_id = resolve_person(&conn, person)?;
            clauses.push(format!(
                "EXISTS(SELECT 1 FROM meeting_participants mp \
                 WHERE mp.meeting_id = m.id AND mp.person_id = ?{})",
                params.len() + 1
            ));
            params.push(SqlValue::Integer(person_id));
        }
        let limit = req.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, 100);
        let offset = req.offset.unwrap_or(0).max(0);
        let limit_idx = params.len() + 1;
        let offset_idx = params.len() + 2;
        params.push(SqlValue::Integer(limit));
        params.push(SqlValue::Integer(offset));

        let sql = format!(
            "SELECT m.id, m.title, m.mode, m.started_at, m.ended_at, \
             (SELECT COUNT(*) FROM segments s WHERE s.meeting_id = m.id) AS segment_count, \
             (m.enhanced_summary IS NOT NULL AND m.enhanced_summary NOT IN ('', '[]')) \
               AS has_summary, \
             (SELECT json_group_array(name) FROM (SELECT DISTINCT \
                COALESCE(s.speaker_name, s.legacy_label, 'Unknown Speaker') AS name \
                FROM resolved_listen_segments s WHERE s.meeting_id=m.id ORDER BY name COLLATE NOCASE)) \
             FROM meetings m WHERE {} \
             ORDER BY m.started_at DESC LIMIT ?{limit_idx} OFFSET ?{offset_idx}",
            clauses.join(" AND "),
        );

        let mut stmt = conn.prepare(&sql).map_err(query_err)?;
        let meetings = stmt
            .query_map(params_from_iter(params.iter()), meeting_row)
            .map_err(query_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(query_err)?;

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({ "meetings": meetings }))
                .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "List action items across kiword Listen meetings, newest meeting first \
                       (items of one meeting keep their stored order). Filter by assignee and/or \
                       requester (id, name or email; an unresolvable or ambiguous value is an \
                       explicit error listing the candidates), by status (open/done/all, default \
                       open) and by a since date (\"YYYY-MM-DD\", inclusive). Each item carries \
                       its task text, assignee, requester, due date, status and the meeting it \
                       belongs to (id, title, startedAt). limit defaults to 50 and is clamped to 200."
    )]
    fn list_action_items(
        &self,
        Parameters(req): Parameters<ListActionItemsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;
        let since_ms = req.since.as_deref().map(parse_date_to_ms).transpose()?;

        let mut clauses: Vec<String> = Vec::new();
        let mut params: Vec<SqlValue> = Vec::new();
        match req.status.unwrap_or(ActionItemStatusFilter::Open) {
            ActionItemStatusFilter::Open => clauses.push("t.status = 'open'".into()),
            ActionItemStatusFilter::Done => clauses.push("t.status = 'done'".into()),
            ActionItemStatusFilter::All => {}
        }
        if let Some(assignee) = &req.assignee {
            // Filter on the view's resolved id, not `tasks.assignee_id`, so an
            // item written as `Speaker N` before the cluster was named still
            // counts as that person's item (COALESCE follows `merged_into`).
            let person_id = resolve_person(&conn, assignee)?;
            clauses.push(format!("t.assignee_person_id = ?{}", params.len() + 1));
            params.push(SqlValue::Integer(person_id));
        }
        if let Some(requester) = &req.requester {
            let person_id = resolve_person(&conn, requester)?;
            clauses.push(format!("t.requester_person_id = ?{}", params.len() + 1));
            params.push(SqlValue::Integer(person_id));
        }
        if let Some(since) = since_ms {
            clauses.push(format!("m.started_at >= ?{}", params.len() + 1));
            params.push(SqlValue::Integer(since));
        }
        let limit = req
            .limit
            .unwrap_or(DEFAULT_ACTION_ITEMS_LIMIT)
            .clamp(1, MAX_ACTION_ITEMS);
        let limit_idx = params.len() + 1;
        params.push(SqlValue::Integer(limit));

        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT t.id, t.text, t.assignee_name, t.assignee_text, t.requester_name, \
             t.requester_text, t.due_at, t.status, \
             m.id, m.title, m.started_at \
             FROM resolved_tasks t JOIN meetings m ON m.id = t.meeting_id \
             {where_clause} \
             ORDER BY m.started_at DESC, t.position ASC, t.id ASC LIMIT ?{limit_idx}"
        );

        let mut stmt = conn.prepare(&sql).map_err(query_err)?;
        let items: Vec<serde_json::Value> = stmt
            .query_map(params_from_iter(params.iter()), |row| {
                Ok(serde_json::json!({
                    "id": row.get::<_, i64>(0)?,
                    "task": row.get::<_, String>(1)?,
                    "assignee": row.get::<_, Option<String>>(2)?,
                    "assigneeText": row.get::<_, Option<String>>(3)?,
                    "requester": row.get::<_, Option<String>>(4)?,
                    "requesterText": row.get::<_, Option<String>>(5)?,
                    "dueAt": row.get::<_, Option<i64>>(6)?,
                    "status": row.get::<_, String>(7)?,
                    "meeting": {
                        "id": row.get::<_, i64>(8)?,
                        "title": row.get::<_, String>(9)?,
                        "startedAt": row.get::<_, i64>(10)?,
                    },
                }))
            })
            .map_err(query_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(query_err)?;

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({ "actionItems": items }))
                .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Describe one kiword Listen person: their current display name, kind \
                       (person/shared), isSelf, their name and email identifiers only (phone, \
                       WeChat and voiceprint data are never returned), the companies derived \
                       from their email domains (each with its name and domain), their most \
                       recent meetings (default 5), their open action items as assignee or \
                       requester (capped at 50) and the people they meet most often (default \
                       5). Accepts an id, name or email; an unresolvable or ambiguous value is \
                       an explicit error listing the candidates."
    )]
    fn get_person(
        &self,
        Parameters(req): Parameters<PersonOverviewRequest>,
    ) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;
        let person_id = resolve_person(&conn, &req.person)?;

        let (name, kind, is_self): (String, String, i64) = conn
            .query_row(
                "SELECT name, kind, is_self FROM people WHERE id = ?1",
                rusqlite::params![person_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    McpError::invalid_params(format!("person {person_id} not found"), None)
                }
                other => query_err(other),
            })?;

        // Identifiers: name and email only. phone, wechat and voiceprints are
        // deliberately excluded so they never leave the app over MCP.
        let identifiers: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT kind, value FROM person_identifiers \
                     WHERE person_id = ?1 AND kind IN ('name', 'email') \
                     ORDER BY kind, value COLLATE NOCASE",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![person_id], |row| {
                    Ok(serde_json::json!({
                        "kind": row.get::<_, String>(0)?,
                        "value": row.get::<_, String>(1)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        // Companies are derived from the person's non-public email domains. The
        // stored company row supplies the display name; a domain with no row
        // yet falls back to the domain itself.
        let companies: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT pc.domain, COALESCE(c.name, pc.domain) AS name \
                     FROM person_companies pc \
                     LEFT JOIN companies c ON c.domain = pc.domain \
                     WHERE pc.person_id = ?1 ORDER BY pc.domain COLLATE NOCASE",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![person_id], |row| {
                    Ok(serde_json::json!({
                        "name": row.get::<_, String>(1)?,
                        "domain": row.get::<_, String>(0)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        // Meetings the person has a participation record for, silently present
        // ones included, so recentMeetings matches list_meetings' person filter.
        let recent_meetings: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT m.id, m.title, m.started_at, m.ended_at, mp.spoke \
                     FROM meeting_participants mp JOIN meetings m ON m.id = mp.meeting_id \
                     WHERE mp.person_id = ?1 AND m.deleted_at IS NULL \
                     ORDER BY m.started_at DESC LIMIT ?2",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![person_id, PERSON_MEETING_LIMIT], |row| {
                    Ok(serde_json::json!({
                        "meetingId": row.get::<_, i64>(0)?,
                        "title": row.get::<_, String>(1)?,
                        "startedAt": row.get::<_, i64>(2)?,
                        "endedAt": row.get::<_, Option<i64>>(3)?,
                        "spoke": row.get::<_, i64>(4)? != 0,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        // Open items this person owns or requested, newest meeting first.
        let open_action_items: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT t.id, t.text, t.assignee_name, t.assignee_text, t.requester_name, \
                     t.requester_text, t.due_at, \
                     m.id, m.title, m.started_at \
                     FROM resolved_tasks t JOIN meetings m ON m.id = t.meeting_id \
                     WHERE t.status = 'open' AND m.deleted_at IS NULL \
                       AND (t.assignee_person_id = ?1 OR t.requester_person_id = ?1) \
                     ORDER BY m.started_at DESC, t.position ASC, t.id ASC LIMIT ?2",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![person_id, PERSON_TASK_LIMIT], |row| {
                    Ok(serde_json::json!({
                        "id": row.get::<_, i64>(0)?,
                        "task": row.get::<_, String>(1)?,
                        "assignee": row.get::<_, Option<String>>(2)?,
                        "assigneeText": row.get::<_, Option<String>>(3)?,
                        "requester": row.get::<_, Option<String>>(4)?,
                        "requesterText": row.get::<_, Option<String>>(5)?,
                        "dueAt": row.get::<_, Option<i64>>(6)?,
                        "meetingId": row.get::<_, i64>(7)?,
                        "meetingTitle": row.get::<_, String>(8)?,
                        "startedAt": row.get::<_, i64>(9)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        // Frequent co-attendees: other real people sharing a meeting (D5). The
        // query is self-contained (the standalone server shares no app code).
        let co_attendees: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT b.person_id, pb.name, count(*) AS meetings, max(m.started_at) AS last_met \
                     FROM meeting_participants a \
                     JOIN meeting_participants b \
                       ON b.meeting_id = a.meeting_id AND b.person_id <> a.person_id \
                     JOIN meetings m ON m.id = a.meeting_id AND m.deleted_at IS NULL \
                     JOIN people pb ON pb.id = b.person_id AND pb.kind = 'person' AND pb.is_self = 0 \
                     WHERE a.person_id = ?1 \
                     GROUP BY b.person_id ORDER BY meetings DESC, last_met DESC LIMIT ?2",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![person_id, PERSON_COOCCURRENCE_LIMIT], |row| {
                    Ok(serde_json::json!({
                        "personId": row.get::<_, i64>(0)?,
                        "name": row.get::<_, String>(1)?,
                        "meetings": row.get::<_, i64>(2)?,
                        "lastMet": row.get::<_, i64>(3)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "personId": person_id,
                "name": name,
                "kind": kind,
                "isSelf": is_self != 0,
                "identifiers": identifiers,
                "companies": companies,
                "recentMeetings": recent_meetings,
                "openActionItems": open_action_items,
                "coAttendees": co_attendees,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Search kiword Listen people by name or email. Returns every candidate \
                       whose current display name, a name alias or an email contains the query \
                       (case-insensitive). Each candidate carries its local personId, display \
                       name, emails and company domains, so an agent can disambiguate same-name \
                       people and then reference the chosen personId in later calls. An empty \
                       query lists everyone."
    )]
    fn search_people(
        &self,
        Parameters(req): Parameters<SearchPeopleRequest>,
    ) -> Result<CallToolResult, McpError> {
        let limit = req.limit.unwrap_or(20).clamp(1, 100);
        let conn = self.open_db()?;
        // The reserved unknown-speaker system row is never a candidate for
        // agents; ordinary name/email matching excludes it.
        let like = format!("%{}%", req.query.trim());
        let mut stmt = conn
            .prepare(
                "SELECT p.id, p.name, \
                        GROUP_CONCAT(DISTINCT e.value) AS emails, \
                        GROUP_CONCAT(DISTINCT pc.domain) AS companies \
                 FROM people p \
                 LEFT JOIN person_identifiers e ON e.person_id = p.id AND e.kind = 'email' \
                 LEFT JOIN person_companies pc ON pc.person_id = p.id \
                 WHERE p.is_system = 0 AND ( \
                     p.name LIKE ?1 COLLATE NOCASE \
                     OR EXISTS (SELECT 1 FROM person_identifiers i \
                                WHERE i.person_id = p.id AND i.value LIKE ?1 COLLATE NOCASE) \
                 ) \
                 GROUP BY p.id, p.name \
                 ORDER BY p.name COLLATE NOCASE, p.id \
                 LIMIT ?2",
            )
            .map_err(query_err)?;
        let rows: Vec<serde_json::Value> = stmt
            .query_map(rusqlite::params![like, limit], |row| {
                let emails: Option<String> = row.get(2)?;
                let companies: Option<String> = row.get(3)?;
                Ok(serde_json::json!({
                    "personId": row.get::<_, i64>(0)?,
                    "name": row.get::<_, String>(1)?,
                    "emails": split_csv(emails),
                    "companies": split_csv(companies),
                }))
            })
            .map_err(query_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(query_err)?;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({ "results": rows }))
                .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Describe one kiword Listen company: its display name, email domain and \
                       notes, the people derived from that domain, its meetings (default 5, \
                       newest first) and its open action items assigned to anyone there \
                       (capped at 50). Accepts a domain (case-insensitive) or the company's \
                       display name; an unknown value is an explicit error."
    )]
    fn get_company(
        &self,
        Parameters(req): Parameters<CompanyOverviewRequest>,
    ) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;
        let (domain, name, notes) = resolve_company(&conn, &req.company)?;

        // People derived from the domain, name order for a stable listing.
        let people: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT p.id, p.name FROM person_companies pc \
                     JOIN people p ON p.id = pc.person_id \
                     WHERE pc.domain = ?1 ORDER BY p.name COLLATE NOCASE, p.id LIMIT ?2",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![domain, COMPANY_PEOPLE_LIMIT], |row| {
                    Ok(serde_json::json!({
                        "personId": row.get::<_, i64>(0)?,
                        "name": row.get::<_, String>(1)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        // Meetings anyone at the company took part in, newest first.
        let meetings: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT m.id, m.title, m.started_at \
                     FROM person_companies pc \
                     JOIN meeting_participants mp ON mp.person_id = pc.person_id \
                     JOIN meetings m ON m.id = mp.meeting_id \
                     WHERE pc.domain = ?1 AND m.deleted_at IS NULL \
                     ORDER BY m.started_at DESC LIMIT ?2",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![domain, PERSON_MEETING_LIMIT], |row| {
                    Ok(serde_json::json!({
                        "meetingId": row.get::<_, i64>(0)?,
                        "title": row.get::<_, String>(1)?,
                        "startedAt": row.get::<_, i64>(2)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        // Open items assigned to anyone at the company, newest meeting first.
        let open_action_items: Vec<serde_json::Value> = {
            let mut stmt = conn
                .prepare(
                    "SELECT t.id, t.text, t.assignee_name, t.assignee_text, t.requester_name, \
                     t.requester_text, t.due_at, \
                     m.id, m.title, m.started_at \
                     FROM resolved_tasks t JOIN meetings m ON m.id = t.meeting_id \
                     WHERE t.status = 'open' AND m.deleted_at IS NULL \
                       AND t.assignee_person_id IN \
                           (SELECT person_id FROM person_companies WHERE domain = ?1) \
                     ORDER BY m.started_at DESC, t.position ASC, t.id ASC LIMIT ?2",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![domain, PERSON_TASK_LIMIT], |row| {
                    Ok(serde_json::json!({
                        "id": row.get::<_, i64>(0)?,
                        "task": row.get::<_, String>(1)?,
                        "assignee": row.get::<_, Option<String>>(2)?,
                        "assigneeText": row.get::<_, Option<String>>(3)?,
                        "requester": row.get::<_, Option<String>>(4)?,
                        "requesterText": row.get::<_, Option<String>>(5)?,
                        "dueAt": row.get::<_, Option<i64>>(6)?,
                        "meetingId": row.get::<_, i64>(7)?,
                        "meetingTitle": row.get::<_, String>(8)?,
                        "startedAt": row.get::<_, i64>(9)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "domain": domain,
                "name": name,
                "notes": notes,
                "people": people,
                "meetings": meetings,
                "openActionItems": open_action_items,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Search kiword Listen content. scope='transcripts' (default) runs a \
                       full-text search (FTS5) over speech segments and returns the best \
                       snippet with its wall-clock start time (epoch ms); scope='scratchpad' or 'summary' \
                       keyword-search the user scratchpad or the AI summary and return a \
                       short excerpt. Dictation meetings are never searched."
    )]
    fn search_meetings(
        &self,
        Parameters(req): Parameters<SearchMeetingsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let limit = req.limit.unwrap_or(DEFAULT_SEARCH_LIMIT).max(1);
        let results = match req.scope.unwrap_or(SearchScope::Transcripts) {
            SearchScope::Transcripts => self.search_transcripts(&req.query, limit)?,
            SearchScope::Scratchpad => {
                self.search_meeting_column(&req.query, "user_scratchpad", limit)?
            }
            SearchScope::Summary => {
                self.search_meeting_column(&req.query, "enhanced_summary", limit)?
            }
        };

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({ "results": results }))
                .map_err(serialize_err)?,
        )]))
    }

    /// FTS5 search over speech segments, newest meetings first. Two steps:
    /// (1) collect distinct hit meetings via MATCH + DISTINCT (auxiliary
    /// functions like snippet() cannot be combined with grouping), then
    /// (2) fetch one earliest snippet per meeting in its own FTS5 query.
    fn search_transcripts(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, McpError> {
        let match_expr = fts_match_expr(query);
        if match_expr.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.open_db()?;
        let meeting_ids: Vec<i64> = {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT m.id \
                     FROM segments_fts f \
                     JOIN segments s ON s.id = f.rowid \
                     JOIN meetings m ON m.id = s.meeting_id \
                     WHERE segments_fts MATCH ?1 AND m.mode != 'dictation' \
                       AND m.deleted_at IS NULL \
                     ORDER BY m.started_at DESC LIMIT ?2",
                )
                .map_err(query_err)?;
            // Bind to a local first: a tail expression's temporaries live
            // until the end of the block, which would outlive `stmt`.
            let ids: Vec<i64> = stmt
                .query_map(rusqlite::params![match_expr, limit], |row| row.get(0))
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            ids
        };

        let mut results = Vec::new();
        for meeting_id in meeting_ids {
            let mut stmt = conn
                .prepare(
                    "SELECT m.id, m.title, m.mode, m.started_at, m.ended_at, \
                     s.start_ms, \
                     snippet(segments_fts, 0, '[', ']', '…', 24), \
                     COALESCE(s.legacy_label, s.speaker_name, 'Unknown Speaker') \
                     FROM segments_fts f \
                     JOIN resolved_listen_segments s ON s.id = f.rowid \
                     JOIN meetings m ON m.id = s.meeting_id \
                     WHERE segments_fts MATCH ?1 AND s.meeting_id = ?2 \
                       AND m.deleted_at IS NULL \
                     ORDER BY s.start_ms ASC LIMIT 1",
                )
                .map_err(query_err)?;
            let hit = stmt
                .query_row(rusqlite::params![match_expr, meeting_id], |row| {
                    Ok(serde_json::json!({
                        "meetingId": row.get::<_, i64>(0)?,
                        "title": row.get::<_, String>(1)?,
                        "mode": row.get::<_, String>(2)?,
                        "startedAt": row.get::<_, i64>(3)?,
                        "endedAt": row.get::<_, Option<i64>>(4)?,
                        "startMs": row.get::<_, i64>(5)?,
                        "snippet": row.get::<_, String>(6)?,
                        "speakerName": row.get::<_, String>(7)?,
                    }))
                })
                .map_err(query_err)?;
            results.push(hit);
        }
        Ok(results)
    }

    /// LIKE keyword search over one meetings TEXT column (scratchpad or
    /// enhanced summary), returning a short excerpt around each hit.
    fn search_meeting_column(
        &self,
        query: &str,
        column: &str,
        limit: i64,
    ) -> Result<Vec<serde_json::Value>, McpError> {
        // Callers pass one of two fixed column names, never user input.
        debug_assert!(column == "user_scratchpad" || column == "enhanced_summary");
        let conn = self.open_db()?;
        let sql = format!(
            "SELECT id, title, mode, started_at, ended_at, {column} \
             FROM meetings \
             WHERE mode != 'dictation' AND deleted_at IS NULL \
               AND {column} LIKE ?1 ESCAPE '\\' \
             ORDER BY started_at DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(query_err)?;
        let rows = stmt
            .query_map(rusqlite::params![like_pattern(query), limit], |row| {
                let text: String = row.get(5)?;
                Ok(serde_json::json!({
                    "meetingId": row.get::<_, i64>(0)?,
                    "title": row.get::<_, String>(1)?,
                    "mode": row.get::<_, String>(2)?,
                    "startedAt": row.get::<_, i64>(3)?,
                    "endedAt": row.get::<_, Option<i64>>(4)?,
                    "excerpt": excerpt(&text, query),
                }))
            })
            .map_err(query_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(query_err)?;
        Ok(rows)
    }

    #[tool(
        description = "Get the full overview of one kiword Listen meeting by id: title, mode, \
                       start/end times, attendee identities (personId, current display name, \
                       spoke, and person/shared kind, including silently present attendees), the \
                       user scratchpad, the AI-enhanced summary (as titled sections), AI action \
                       items and the segment count. Note images are local files: the scratchpad \
                       is returned with their references resolved to absolute paths and an \
                       attachments array lists the meeting's files (fileName and absolute path). \
                       Only paths are returned, never image bytes. Returns an explicit error for \
                       unknown ids. The raw transcript is NOT included; use get_transcript_segment \
                       for speech slices."
    )]
    fn get_meeting_overview(
        &self,
        Parameters(req): Parameters<OverviewRequest>,
    ) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;
        // One gate does both jobs: a tombstoned (or unknown) meeting reads as
        // not found, and the uuid names its attachment directory (task 4.3).
        let (title, mode, started_at, ended_at, meeting_uuid): (
            String,
            String,
            i64,
            Option<i64>,
            String,
        ) = conn
            .query_row(
                "SELECT title, mode, started_at, ended_at, uuid FROM meetings \
                 WHERE id = ?1 AND deleted_at IS NULL",
                rusqlite::params![req.meeting_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    McpError::invalid_params(format!("meeting {} not found", req.meeting_id), None)
                }
                other => query_err(other),
            })?;

        let attendees: Vec<serde_json::Value> = {
            let mut stmt = conn.prepare(PARTICIPANTS_SQL).map_err(query_err)?;
            // Bind to a local first: a tail expression's temporaries live
            // until the end of the block, which would outlive `stmt`.
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![req.meeting_id], attendee_row)
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            rows
        };

        let scratchpad: Option<String> = conn
            .query_row(
                "SELECT user_scratchpad FROM meetings WHERE id = ?1",
                rusqlite::params![req.meeting_id],
                |row| row.get(0),
            )
            .map_err(query_err)?;

        // Note images are local files next to the database: resolve the stored
        // references to absolute paths and list the meeting's files, so the
        // agent can read them itself. No image bytes cross the protocol.
        let (scratchpad, attachments) = match attachment_root(&self.db_path) {
            Some(root) => (
                scratchpad.map(|note| resolve_note_attachments(&note, &root)),
                list_meeting_attachments(&root, &meeting_uuid),
            ),
            None => (scratchpad, Vec::new()),
        };

        let summary = self.read_json_column::<Vec<SummarySection>>(
            &conn,
            req.meeting_id,
            "enhanced_summary",
        )?;
        let action_items = {
            let mut stmt = conn
                .prepare(
                    "SELECT id, text, assignee_name, assignee_person_id, assignee_text, \
                     requester_name, requester_person_id, requester_text, status, due_at \
                     FROM resolved_tasks WHERE meeting_id = ?1 \
                     ORDER BY position ASC, id ASC",
                )
                .map_err(query_err)?;
            let rows: Vec<serde_json::Value> = stmt
                .query_map(rusqlite::params![req.meeting_id], |row| {
                    Ok(serde_json::json!({
                        "id": row.get::<_, i64>(0)?,
                        "task": row.get::<_, String>(1)?,
                        "assignee": row.get::<_, Option<String>>(2)?,
                        "assigneeId": row.get::<_, Option<i64>>(3)?,
                        "assigneeText": row.get::<_, Option<String>>(4)?,
                        "requester": row.get::<_, Option<String>>(5)?,
                        "requesterId": row.get::<_, Option<i64>>(6)?,
                        "requesterText": row.get::<_, Option<String>>(7)?,
                        "status": row.get::<_, String>(8)?,
                        "dueAt": row.get::<_, Option<i64>>(9)?,
                    }))
                })
                .map_err(query_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(query_err)?;
            // Keep the previous shape: no tasks reads as null, not [].
            if rows.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::Value::Array(rows)
            }
        };

        let segment_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM segments WHERE meeting_id = ?1",
                rusqlite::params![req.meeting_id],
                |row| row.get(0),
            )
            .map_err(query_err)?;

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "meetingId": req.meeting_id,
                "title": title,
                "mode": mode,
                "startedAt": started_at,
                "endedAt": ended_at,
                "attendees": attendees,
                "userScratchpad": scratchpad,
                "attachments": attachments,
                "enhancedSummary": summary,
                "actionItems": action_items,
                "segmentCount": segment_count,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    /// Read one meetings JSON column and parse it; a NULL or empty column
    /// yields None, a corrupted value degrades to None with a stderr warning
    /// so one bad row cannot break the overview.
    fn read_json_column<T: serde::de::DeserializeOwned>(
        &self,
        conn: &Connection,
        meeting_id: i64,
        column: &str,
    ) -> Result<Option<T>, McpError> {
        // The caller passes a fixed column name, never user input.
        debug_assert!(column == "enhanced_summary");
        let raw: Option<String> = conn
            .query_row(
                &format!("SELECT {column} FROM meetings WHERE id = ?1"),
                rusqlite::params![meeting_id],
                |row| row.get(0),
            )
            .map_err(query_err)?;
        let raw = match raw {
            Some(text) if !text.trim().is_empty() => text,
            _ => return Ok(None),
        };
        match serde_json::from_str(&raw) {
            Ok(parsed) => Ok(Some(parsed)),
            Err(err) => {
                eprintln!("kiword-listen-mcp-server: corrupted {column} of meeting {meeting_id}: {err}");
                Ok(None)
            }
        }
    }

    #[tool(
        description = "Read transcript segments of one kiword Listen meeting by id, oldest \
                       first. Times are absolute wall-clock epoch ms. Optionally filter \
                       by speaker name, a wall-clock time window (overlapping segments match) or \
                       a keyword inside the text; at most 500 segments are returned. Unknown \
                       meeting ids are an explicit error."
    )]
    fn get_transcript_segment(
        &self,
        Parameters(req): Parameters<TranscriptSegmentRequest>,
    ) -> Result<CallToolResult, McpError> {
        let conn = self.open_db()?;
        conn.query_row(
            "SELECT 1 FROM meetings WHERE id = ?1 AND deleted_at IS NULL",
            rusqlite::params![req.meeting_id],
            |_| Ok(()),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                McpError::invalid_params(format!("meeting {} not found", req.meeting_id), None)
            }
            other => query_err(other),
        })?;

        let mut clauses: Vec<String> = vec!["s.meeting_id = ?1".into()];
        let mut params: Vec<SqlValue> = vec![SqlValue::Integer(req.meeting_id)];
        if let Some(speaker) = req.speaker_name.as_deref() {
            clauses.push(format!(
                "COALESCE(s.legacy_label, s.speaker_name, 'Unknown Speaker') LIKE ?{} ESCAPE '\\'",
                params.len() + 1
            ));
            params.push(SqlValue::Text(like_pattern(speaker)));
        }
        if let Some(range) = &req.time_range {
            // Absolute wall-clock window; any overlap with the segment counts.
            clauses.push(format!(
                "s.end_ms >= ?{} AND s.start_ms <= ?{}",
                params.len() + 1,
                params.len() + 2
            ));
            params.push(SqlValue::Integer(range.start_ms));
            params.push(SqlValue::Integer(range.end_ms));
        }
        if let Some(keyword) = req.keyword.as_deref() {
            clauses.push(format!("s.text LIKE ?{} ESCAPE '\\'", params.len() + 1));
            params.push(SqlValue::Text(like_pattern(keyword)));
        }

        let sql = format!(
            "SELECT COALESCE(s.legacy_label, s.speaker_name, 'Unknown Speaker') AS speaker, \
             s.start_ms, s.end_ms, s.text, s.chapter_title \
             FROM resolved_listen_segments s \
             WHERE {} \
             ORDER BY s.start_ms ASC LIMIT {}",
            clauses.join(" AND "),
            MAX_SEGMENTS,
        );

        let mut stmt = conn.prepare(&sql).map_err(query_err)?;
        let segments = stmt
            .query_map(params_from_iter(params.iter()), |row| {
                Ok(serde_json::json!({
                    "speakerName": row.get::<_, String>(0)?,
                    "startMs": row.get::<_, i64>(1)?,
                    "endMs": row.get::<_, i64>(2)?,
                    "text": row.get::<_, String>(3)?,
                    "chapterTitle": row.get::<_, Option<String>>(4)?,
                }))
            })
            .map_err(query_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(query_err)?;

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "meetingId": req.meeting_id,
                "segments": segments,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Write (whole-replace) the AI-enhanced summary of one kiword Listen \
                       meeting as titled sections. The stored summary may contain edits the \
                       user made in the app, so read it via get_meeting_overview right \
                       before writing and preserve those edits in your sections. An empty \
                       sections array clears the stored summary. The user scratchpad is \
                       never touched; unknown meeting ids are an explicit error."
    )]
    fn write_meeting_summary(
        &self,
        Parameters(req): Parameters<WriteSummaryRequest>,
    ) -> Result<CallToolResult, McpError> {
        let json = if req.sections.is_empty() {
            None
        } else {
            Some(serde_json::to_string(&req.sections).map_err(serialize_err)?)
        };
        let updated = self.update_meeting_column(req.meeting_id, "enhanced_summary", json)?;
        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "meetingId": req.meeting_id,
                "summaryWritten": updated,
            }))
            .map_err(serialize_err)?,
        )]))
    }

    #[tool(
        description = "Write the AI action items of one kiword Listen meeting. Send the full \
                       list as it now stands: items are matched by identity (normalized text \
                       plus assignee), so existing items keep their id and the user's future \
                       edits, new items are inserted and missing ones are deleted. Identify an \
                       assignee or requester by a numeric person id (from search_people or \
                       get_person), by a name from get_meeting_overview's attendees, or with \
                       'Speaker N' for a speaker that is not named yet; give multiple \
                       assignees with the assignees array. A numeric id selects exactly one \
                       person and an unknown id rejects the whole write; a name that matches \
                       nobody or several people is kept as text without linking anyone. Each \
                       item is a task, an optional assignee or assignees, an optional \
                       requester, an optional ISO due date and a status of 'open' or 'done'. \
                       An empty items array clears the list. The user scratchpad is never \
                       touched; unknown meeting ids are an explicit error."
    )]
    fn write_meeting_action_items(
        &self,
        Parameters(req): Parameters<WriteActionItemsRequest>,
    ) -> Result<CallToolResult, McpError> {
        let mut conn = self.open_db()?;
        ensure_task_schema(&conn)?;
        // Resolve every item into rows up front so a bad item never writes
        // partial data (all-or-nothing on the transaction below).
        let rows = plan_task_rows(&conn, req.meeting_id, &req.items)?;

        // Immediate: take the write lock up front so the tombstone check and
        // the task writes commit as one unit a concurrent delete cannot slip
        // into (spec: a late write must not resurrect a deleted meeting).
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(busy_or_query_err)?;
        let alive: Option<bool> = tx
            .query_row(
                "SELECT deleted_at IS NULL FROM meetings WHERE id = ?1",
                [req.meeting_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(query_err)?;
        if alive != Some(true) {
            return Err(McpError::invalid_params(
                format!("meeting {} not found", req.meeting_id),
                None,
            ));
        }
        // A replay of the last write (the stored rows already match) must
        // leave the sync-tracking columns alone, so only write and bump the
        // revision when the planned rows actually differ (spec: same content
        // changes no timestamps).
        if rows != read_task_rows(&tx, req.meeting_id)? {
            for row in &rows {
                tx.execute(
                    "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, assignee_cluster_key, \
                     assignee_text, requester_id, requester_cluster_key, requester_text, status, due_at, position) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
                     ON CONFLICT(meeting_id, item_key) DO UPDATE SET \
                     text = excluded.text, assignee_id = excluded.assignee_id, \
                     assignee_cluster_key = excluded.assignee_cluster_key, \
                     assignee_text = excluded.assignee_text, requester_id = excluded.requester_id, \
                     requester_cluster_key = excluded.requester_cluster_key, \
                     requester_text = excluded.requester_text, status = excluded.status, \
                     due_at = excluded.due_at, position = excluded.position",
                    rusqlite::params![
                        row.meeting_id,
                        row.item_key,
                        row.text,
                        row.assignee_id,
                        row.assignee_cluster_key,
                        row.assignee_text,
                        row.requester_id,
                        row.requester_cluster_key,
                        row.requester_text,
                        row.status,
                        row.due_at,
                        row.position,
                    ],
                )
                .map_err(query_err)?;
            }
            delete_stale_tasks(&tx, req.meeting_id, &rows)?;
            bump_meeting_revision(&tx, req.meeting_id)?;
        }
        tx.commit().map_err(busy_or_query_err)?;

        Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string_pretty(&serde_json::json!({
                "meetingId": req.meeting_id,
                "actionItemsWritten": !req.items.is_empty(),
                "items": rows.len(),
            }))
            .map_err(serialize_err)?,
        )]))
    }

    /// Whole-replace the AI-owned summary column. An empty array was already
    /// mapped to None (SQL NULL). Write conflicts with the main app surface
    /// as an explicit busy error after the timeout.
    fn update_meeting_column(
        &self,
        meeting_id: i64,
        column: &str,
        json: Option<String>,
    ) -> Result<bool, McpError> {
        // The caller passes a fixed column name, never user input.
        debug_assert!(column == "enhanced_summary");
        let mut conn = self.open_db()?;
        let tx = conn.transaction().map_err(busy_or_query_err)?;
        // A same-value rewrite (an agent replaying its last write) leaves the
        // revision untouched, and the deleted_at guard keeps a tombstoned
        // meeting from ever matching (spec: late writes fail untouched).
        let changed = tx
            .execute(
                &format!(
                    "UPDATE meetings SET {column} = ?1 \
                     WHERE id = ?2 AND {column} IS NOT ?1 AND deleted_at IS NULL"
                ),
                rusqlite::params![json, meeting_id],
            )
            .map_err(busy_or_query_err)?;
        if changed == 0 {
            // Same stored value: fine as long as the meeting is alive.
            // Unknown and tombstoned ids read as the documented not-found.
            let alive: Option<bool> = tx
                .query_row(
                    "SELECT deleted_at IS NULL FROM meetings WHERE id = ?1",
                    [meeting_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(query_err)?;
            if alive != Some(true) {
                return Err(McpError::invalid_params(
                    format!("meeting {meeting_id} not found"),
                    None,
                ));
            }
            return Ok(json.is_some());
        }
        bump_meeting_revision(&tx, meeting_id)?;
        tx.commit().map_err(busy_or_query_err)?;
        Ok(json.is_some())
    }
}

#[tool_handler]
impl ServerHandler for ListenServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::from_build_env())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
        .with_instructions(
            "Access to the kiword Listen meeting database. The Kiword Listen desktop app is \
             required because the server reads its local listen.db. If a tool reports \
             app_missing or db_missing, call get_app_status, then give the user the install \
             options (winget install --id Kiword.Listen -e, https://www.kiword.app/listen, or \
             https://github.com/KiwordApp/KiwordListen/releases/latest); after the user \
             installs Kiword Listen and opens it once, retry the original tool call on the \
             same connection. Call install_listen only when the user asks to install it. \
             Onboarding tools: get_app_status (installation state plus install command and \
             links) and install_listen (starts the install on Windows with winget or opens \
             the download page). Read tools: list_meetings \
             (meeting index, optionally by participant), get_meeting_overview (metadata, \
             attendees, AI summary, action items, user scratchpad with note-image references \
             resolved to absolute local paths plus an attachments list), get_transcript_segment \
             (speech slices), search_meetings (FTS5 transcripts plus scratchpad/summary \
             search), get_live_transcript and get_active_participants (meeting in progress; \
             each heard participant carries its resolved personId for get_person), \
             list_action_items (action items by assignee/requester/status/date across meetings), \
             get_person (one person's name and email identifiers, companies, recent \
             meetings, open action items and frequent co-attendees; phone, WeChat and \
             voiceprint data are never returned) and get_company (one company's name, domain, \
             notes, derived people, meetings and open action items). A person is named by id, \
             name or email, and a company by domain or display name: an \
             unresolvable or ambiguous reference is an error that lists the candidates, never \
             an empty result. Write \
             tools, reserved for your workflow: write_meeting_summary whole-replaces the \
             summary, which the user can also edit in the app, so read the latest summary \
             via get_meeting_overview right before writing and preserve the user's edits; \
             write_meeting_action_items sends the meeting's full action-item list and upserts \
             it by identity, so ids stay stable, existing items keep the user's future edits, \
             new items are inserted and missing ones are deleted (an empty list clears them). \
             Name an assignee or requester with the names from get_meeting_overview's \
             attendees, or 'Speaker N' for a speaker that is not named yet, and give several \
             assignees with the assignees array; the user scratchpad belongs to the app alone."
                .to_string(),
        )
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn query_err(e: rusqlite::Error) -> McpError {
    McpError::internal_error(format!("listen.db query failed: {e}"), None)
}

fn serialize_err(e: serde_json::Error) -> McpError {
    McpError::internal_error(format!("serialize tool result failed: {e}"), None)
}

/// A GROUP_CONCAT value is a comma-separated list or NULL; split it into the
/// individual entries, dropping the empty string NULL produces for no rows.
fn split_csv(value: Option<String>) -> Vec<String> {
    match value {
        Some(s) if !s.is_empty() => s.split(',').map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// A write that lost the race with the main app is a busy error the caller can
/// retry, not a generic query failure; everything else stays a query error.
fn busy_or_query_err(e: rusqlite::Error) -> McpError {
    match &e {
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::DatabaseBusy
                || err.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            McpError::internal_error(
                "listen.db is busy (the kiword app is writing); retry in a moment".to_string(),
                None,
            )
        }
        _ => query_err(e),
    }
}

/// Parse "YYYY-MM-DD" (UTC midnight) to epoch milliseconds; anything else
/// is a client parameter error.
fn parse_date_to_ms(date: &str) -> Result<i64, McpError> {
    let day = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| {
        McpError::invalid_params(format!("invalid date '{date}': expected YYYY-MM-DD"), None)
    })?;
    Ok(day
        .and_hms_opt(0, 0, 0)
        .expect("midnight is a valid time")
        .and_utc()
        .timestamp_millis())
}

/// Build an FTS5 MATCH expression: every whitespace-separated word becomes a
/// quoted phrase so user input can never inject FTS query syntax.
fn fts_match_expr(query: &str) -> String {
    query
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Case-insensitive containment pattern for LIKE with ESCAPE '\'.
fn like_pattern(query: &str) -> String {
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// Short excerpt around the first (case-insensitive) hit, +/- 60 characters,
/// with ellipses marking truncated sides.
fn excerpt(text: &str, query: &str) -> String {
    const RADIUS: usize = 60;
    let lower_text = text.to_lowercase();
    let lower_query = query.to_lowercase();
    let Some(pos) = lower_text.find(&lower_query) else {
        return text.chars().take(RADIUS * 2).collect();
    };
    let start = pos.saturating_sub(RADIUS);
    let end = (pos + lower_query.len() + RADIUS).min(text.len());
    // Do not cut a multi-byte character in half.
    let end = (start..=text.len())
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(end);
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(&text[start..end]);
    if end < text.len() {
        out.push('…');
    }
    out
}

/// The attachment directory that sits next to `listen.db`. The app derives it
/// from the same data root, so a portable relocation follows (design: the MCP
/// server resolves references and lists files).
fn attachment_root(db_path: &Path) -> Option<PathBuf> {
    db_path.parent().map(|dir| dir.join("attachments"))
}

/// Rewrite every `attachments/<meeting_id>/<file>` reference in a note to its
/// absolute path. The stored value is never touched, and a reference that
/// would climb out of the attachments directory is left as written.
fn resolve_note_attachments(note: &str, root: &Path) -> String {
    // An image serializes as `![alt](attachments/<meeting_id>/<file>)`, so the
    // destination's opening `](` is the marker; matching a bare `attachments/`
    // would also rewrite an http(s) link that happens to contain the word.
    const DEST_PREFIX: &str = "](attachments/";
    // A reference ends at the first character that cannot be part of a path in
    // a markdown destination, so `![alt](attachments/…)` stops at `)`.
    fn is_reference_end(c: char) -> bool {
        c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']' | '}' | ',')
    }

    let mut out = String::with_capacity(note.len());
    let mut rest = note;
    while let Some(pos) = rest.find(DEST_PREFIX) {
        out.push_str(&rest[..pos]);
        out.push_str("](");
        let after = &rest[pos + DEST_PREFIX.len()..];
        let end = after.find(is_reference_end).unwrap_or(after.len());
        let relative = &after[..end];
        if relative.split('/').any(|segment| segment == "..") {
            out.push_str("attachments/");
            out.push_str(relative);
        } else {
            // Join segment by segment so the result uses the platform separator
            // throughout; a plain `root.join(relative)` would keep the inner
            // forward slashes of the reference on Windows.
            let mut resolved = root.to_path_buf();
            resolved.extend(relative.split('/').filter(|segment| !segment.is_empty()));
            out.push_str(&resolved.to_string_lossy());
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Every file in a meeting's attachment directory as `{ fileName, path }`,
/// sorted by name. The directory is keyed by the meeting's uuid, matching the
/// desktop app's storage layout. A missing directory reads as an empty list,
/// so a meeting without attachments is not an error.
fn list_meeting_attachments(root: &Path, meeting_uuid: &str) -> Vec<serde_json::Value> {
    let Ok(entries) = std::fs::read_dir(root.join(meeting_uuid)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_file()).unwrap_or(false))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            serde_json::json!({
                "fileName": path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                "path": path.to_string_lossy(),
            })
        })
        .collect()
}

/// Map one `list_meetings` row to its JSON shape.
fn meeting_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<serde_json::Value> {
    Ok(serde_json::json!({
        "id": row.get::<_, i64>(0)?,
        "title": row.get::<_, String>(1)?,
        "mode": row.get::<_, String>(2)?,
        "startedAt": row.get::<_, i64>(3)?,
        "endedAt": row.get::<_, Option<i64>>(4)?,
        "segmentCount": row.get::<_, i64>(5)?,
        "hasSummary": row.get::<_, i64>(6)? != 0,
        "attendees": serde_json::from_str::<Vec<String>>(&row.get::<_, String>(7)?)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e)))?,
    }))
}

/// Speakers actually heard in a meeting, with the person each line resolves to
/// (`null` when the speaker is not linked to a person). Names come from
/// `resolved_listen_segments` so labels stay identical across the server.
const HEARD_SPEAKERS_SQL: &str = "SELECT DISTINCT COALESCE(v.speaker_name, v.legacy_label, 'Unknown Speaker') AS name, \
     CASE WHEN COALESCE(v.speaker_name, v.legacy_label, 'Unknown Speaker') = 'Unknown Speaker' \
          THEN NULL ELSE s.speaker_id END AS person_id \
     FROM resolved_listen_segments v \
     JOIN segments s ON s.id = v.id \
     WHERE v.meeting_id = ?1 \
     ORDER BY name COLLATE NOCASE";

/// Everyone recorded as a participant, silently present attendees included.
const PARTICIPANTS_SQL: &str = "SELECT p.id, p.name, mp.spoke, p.kind \
    FROM meeting_participants mp JOIN people p ON p.id = mp.person_id \
    WHERE mp.meeting_id = ?1 ORDER BY p.name COLLATE NOCASE";

/// Segments of the meeting in progress: its whole current timeline, capped.
const SQL_ACTIVE_SEGMENTS: &str = "SELECT s.start_ms, s.end_ms, \
     COALESCE(s.legacy_label, s.speaker_name, 'Unknown Speaker') AS speaker, \
     s.is_overlapping, s.text \
     FROM resolved_listen_segments s \
     WHERE s.meeting_id = ?1 \
     ORDER BY s.start_ms ASC \
     LIMIT ?2";

/// Recent segments of completed Meetings inside the requested time window.
const SQL_RECENT_SEGMENTS: &str = "SELECT s.start_ms, s.end_ms, \
     COALESCE(s.legacy_label, s.speaker_name, 'Unknown Speaker') AS speaker, \
     s.is_overlapping, s.text \
     FROM resolved_listen_segments s \
     JOIN meetings m ON m.id = s.meeting_id AND m.mode = 'meeting' \
       AND m.deleted_at IS NULL \
     WHERE s.start_ms >= ?1 \
     ORDER BY s.start_ms ASC \
     LIMIT ?2";

/// Most recent still-active Meeting row, or `None`. Only `mode = 'meeting'`
/// counts as a meeting in progress: dictation and lecture rows never satisfy
/// MCP consumers looking for a meeting.
fn find_active_meeting(conn: &Connection) -> Result<Option<i64>, rusqlite::Error> {
    conn.query_row(
        "SELECT id FROM meetings \
         WHERE mode = 'meeting' AND ended_at IS NULL \
         ORDER BY started_at DESC \
         LIMIT 1",
        [],
        |row| row.get(0),
    )
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(other),
    })
}

/// Resolve a person reference to exactly one `people.id`: a numeric id is taken
/// as-is, a string is matched case-insensitively against the person's current
/// name and any of its identifiers (a name variant or an email). Zero matches,
/// or several, are a client error that lists the candidates, never a silent
/// empty result (listen-person-queries).
fn resolve_person(conn: &Connection, person: &PersonRef) -> Result<i64, McpError> {
    let needle = match person {
        PersonRef::Id(id) => return Ok(*id),
        PersonRef::Name(name) => name.trim(),
    };
    if needle.is_empty() {
        return Err(McpError::invalid_params("person is empty", None));
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, name FROM people WHERE is_system = 0 AND name = ?1 COLLATE NOCASE \
             UNION \
             SELECT p.id, p.name FROM people p \
             JOIN person_identifiers i ON i.person_id = p.id \
             WHERE p.is_system = 0 AND i.value = ?1 COLLATE NOCASE",
        )
        .map_err(query_err)?;
    let mut candidates: Vec<(i64, String)> = stmt
        .query_map([needle], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(query_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query_err)?;
    candidates.sort();
    candidates.dedup();
    match candidates.as_slice() {
        [] => Err(McpError::invalid_params(
            format!("no person matches '{needle}'"),
            None,
        )),
        [(id, _)] => Ok(*id),
        many => {
            let listed = many
                .iter()
                .map(|(id, name)| format!("{name} (#{id})"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(McpError::invalid_params(
                format!("'{needle}' matches several people: {listed}"),
                None,
            ))
        }
    }
}

/// Resolve a company to its `(domain, name, notes)`: a stored `companies` row
/// matches by domain (case-insensitive) or display name; a domain the person
/// data knows but no row was stored for yet falls back to itself as the name.
/// An unknown value is an explicit client error, never an empty result.
fn resolve_company(
    conn: &Connection,
    company: &str,
) -> Result<(String, String, Option<String>), McpError> {
    let needle = company.trim();
    if needle.is_empty() {
        return Err(McpError::invalid_params("company is empty", None));
    }
    let stored = conn
        .query_row(
            "SELECT domain, name, notes FROM companies \
             WHERE domain = ?1 COLLATE NOCASE OR name = ?1 COLLATE NOCASE \
             ORDER BY (domain = ?1 COLLATE NOCASE) DESC, name COLLATE NOCASE LIMIT 1",
            [needle],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(query_err)?;
    if let Some(found) = stored {
        return Ok(found);
    }
    let derived = conn
        .query_row(
            "SELECT DISTINCT domain FROM person_companies WHERE domain = ?1 COLLATE NOCASE LIMIT 1",
            [needle],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(query_err)?;
    match derived {
        Some(domain) => Ok((domain.clone(), domain, None)),
        None => Err(McpError::invalid_params(
            format!("no company matches '{needle}'"),
            None,
        )),
    }
}

/// Separator inside `item_key` between the normalized text and the raw assignee
/// text (ASCII unit separator, which never appears in pasted chat text).
const ITEM_KEY_SEP: char = '\u{1f}';

/// One `tasks` row ready to be upserted, already resolved to a person id or a
/// voice cluster of the meeting (or left as free text).
#[derive(PartialEq)]
struct TaskRow {
    meeting_id: i64,
    item_key: String,
    text: String,
    assignee_id: Option<i64>,
    assignee_cluster_key: Option<String>,
    assignee_text: Option<String>,
    requester_id: Option<i64>,
    requester_cluster_key: Option<String>,
    requester_text: Option<String>,
    status: String,
    due_at: Option<i64>,
    position: i64,
}

/// The standalone server shares no code with the app, so it refuses to touch a
/// database built by an older kiword without the people-centric tables instead
/// of silently degrading (design Risks).
fn ensure_task_schema(conn: &Connection) -> Result<(), McpError> {
    for table in ["people", "tasks"] {
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                [table],
                |row| row.get(0),
            )
            .map_err(query_err)?;
        if !exists {
            return Err(McpError::internal_error(
                format!(
                    "listen.db has no '{table}' table. Upgrade kiword, start it once so it \
                     rebuilds the schema, then retry."
                ),
                None,
            ));
        }
    }
    Ok(())
}

/// Turn the request items into `tasks` rows without touching the database:
/// each item becomes one row per assignee, in order. Any bad value (an
/// unparsable due date) fails here, so the write below is all-or-nothing.
fn plan_task_rows(
    conn: &Connection,
    meeting_id: i64,
    items: &[ActionItem],
) -> Result<Vec<TaskRow>, McpError> {
    let mut rows: Vec<TaskRow> = Vec::new();
    let mut position: i64 = 0;
    for item in items {
        let normalized = item.task.trim().to_lowercase();
        // `assignees` (when non-empty) wins over the single `assignee`; neither
        // yields one unassigned row (D6, "one assignee per row").
        let assignees: Vec<Option<&PersonRef>> = match (&item.assignees, &item.assignee) {
            (Some(parties), _) if !parties.is_empty() => {
                parties.iter().map(Some).collect()
            }
            (_, Some(party)) => vec![Some(party)],
            _ => vec![None],
        };
        for assignee in assignees {
            let (assignee_id, assignee_cluster_key, assignee_text) =
                resolve_task_party(conn, meeting_id, assignee)?;
            let (requester_id, requester_cluster_key, requester_text) =
                resolve_task_party(conn, meeting_id, item.requester.as_ref())?;
            let due_at = match item.due.as_deref() {
                Some(date) if !date.trim().is_empty() => Some(parse_date_to_ms(date)?),
                _ => None,
            };
            // The row key uses the resolved identity (person id, cluster key or
            // free text), never the raw input text, so two same-name people keep
            // separate rows and each row keeps a stable id across reordered
            // writes and after a person is renamed.
            let identity = match (assignee_id, assignee_cluster_key.as_deref(), assignee_text.as_deref()) {
                (Some(id), _, _) => format!("p:{id}"),
                (_, Some(cluster), _) => format!("c:{cluster}"),
                (_, _, Some(text)) => format!("t:{text}"),
                _ => "none".to_string(),
            };
            let item_key = format!("{normalized}{ITEM_KEY_SEP}{identity}");
            rows.push(TaskRow {
                meeting_id,
                item_key,
                text: item.task.trim().to_string(),
                assignee_id,
                assignee_cluster_key,
                assignee_text,
                requester_id,
                requester_cluster_key,
                requester_text,
                status: item.status.as_str().to_string(),
                due_at,
                position,
            });
            position += 1;
        }
    }
    Ok(rows)
}

/// Resolve an assignee/requester reference to a person id or a cluster key of
/// this meeting, plus the raw fallback text to persist. A numeric id selects
/// that exact person and is an error when it does not exist (never a silent
/// fallback). A name wins as a person only when it names exactly one; an exact
/// `Speaker N` points at that display index's cluster; anything else (a
/// nickname, an unknown or ambiguous name) is left as free text, never guessed.
fn resolve_task_party(
    conn: &Connection,
    meeting_id: i64,
    party: Option<&PersonRef>,
) -> Result<(Option<i64>, Option<String>, Option<String>), McpError> {
    let Some(party) = party else {
        return Ok((None, None, None));
    };
    match party {
        PersonRef::Id(id) => {
            let exists: bool = conn
                .query_row(
                    "SELECT 1 FROM people WHERE id = ?1 AND is_system = 0",
                    rusqlite::params![id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(query_err)?
                .is_some();
            if !exists {
                return Err(McpError::invalid_params(
                    format!("person {id} not found"),
                    None,
                ));
            }
            Ok((Some(*id), None, None))
        }
        PersonRef::Name(text) => {
            let text = text.trim();
            if text.is_empty() {
                return Ok((None, None, None));
            }
            if let Some(id) = resolve_person_id_opt(conn, text)? {
                return Ok((Some(id), None, None));
            }
            if let Some(index) = parse_speaker_index(text) {
                let cluster: Option<String> = conn
                    .query_row(
                        "SELECT cluster_key FROM meeting_speakers \
                         WHERE meeting_id = ?1 AND display_index = ?2",
                        rusqlite::params![meeting_id, index],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(query_err)?;
                if let Some(key) = cluster {
                    return Ok((None, Some(key), None));
                }
            }
            Ok((None, None, Some(text.to_string())))
        }
    }
}

/// The single `people.id` an identifier names, or `None` when it names nobody
/// or several people. Unlike `resolve_person` this is not an error: a task
/// keeps such text as its free-text assignee.
fn resolve_person_id_opt(conn: &Connection, needle: &str) -> Result<Option<i64>, McpError> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM people WHERE is_system = 0 AND name = ?1 COLLATE NOCASE \
             UNION \
             SELECT person_id FROM person_identifiers WHERE value = ?1 COLLATE NOCASE",
        )
        .map_err(query_err)?;
    let mut ids: Vec<i64> = stmt
        .query_map([needle], |row| row.get(0))
        .map_err(query_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query_err)?;
    ids.sort_unstable();
    ids.dedup();
    Ok(match ids.as_slice() {
        [id] => Some(*id),
        _ => None,
    })
}

/// Parse an exact "Speaker N" (case-insensitive) into N; anything else, or a
/// non-positive N, is not a speaker reference.
fn parse_speaker_index(text: &str) -> Option<i64> {
    let rest = text.trim().to_ascii_lowercase();
    let digits = rest.strip_prefix("speaker ")?.trim();
    digits.parse::<i64>().ok().filter(|index| *index > 0)
}

/// Delete the meeting's tasks that this write did not produce, keeping the ids
/// of everything still present (D6 upsert semantics).
fn delete_stale_tasks(
    tx: &rusqlite::Transaction<'_>,
    meeting_id: i64,
    rows: &[TaskRow],
) -> Result<(), McpError> {
    let keep: HashSet<&str> = rows.iter().map(|row| row.item_key.as_str()).collect();
    let stale: Vec<i64> = {
        let mut stmt = tx
            .prepare("SELECT id, item_key FROM tasks WHERE meeting_id = ?1")
            .map_err(query_err)?;
        let existing: Vec<(i64, String)> = stmt
            .query_map([meeting_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(query_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(query_err)?;
        existing
            .into_iter()
            .filter(|(_, key)| !keep.contains(key.as_str()))
            .map(|(id, _)| id)
            .collect()
    };
    for id in stale {
        tx.execute("DELETE FROM tasks WHERE id = ?1", [id])
            .map_err(query_err)?;
    }
    Ok(())
}

/// Read the meeting's stored task rows in write order (position, then id) so
/// a replay of the last write can be detected before touching anything.
fn read_task_rows(
    tx: &rusqlite::Transaction<'_>,
    meeting_id: i64,
) -> Result<Vec<TaskRow>, McpError> {
    let mut stmt = tx
        .prepare(
            "SELECT meeting_id, item_key, text, assignee_id, assignee_cluster_key, \
             assignee_text, requester_id, requester_cluster_key, requester_text, \
             status, due_at, position \
             FROM tasks WHERE meeting_id = ?1 ORDER BY position, id",
        )
        .map_err(query_err)?;
    let rows = stmt
        .query_map([meeting_id], |row| {
            Ok(TaskRow {
                meeting_id: row.get(0)?,
                item_key: row.get(1)?,
                text: row.get(2)?,
                assignee_id: row.get(3)?,
                assignee_cluster_key: row.get(4)?,
                assignee_text: row.get(5)?,
                requester_id: row.get(6)?,
                requester_cluster_key: row.get(7)?,
                requester_text: row.get(8)?,
                status: row.get(9)?,
                due_at: row.get(10)?,
                position: row.get(11)?,
            })
        })
        .map_err(query_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query_err)?;
    Ok(rows)
}

/// Record that a meeting's local content changed: bump `sync_version`, mark
/// the row dirty and refresh `updated_at`, mirroring the desktop app's
/// revision tracking so MCP writes join the same sync queue. Callers run
/// this inside their write transaction, so a rollback keeps all three fields
/// untouched; `remote_version` and `created_at` are never written here.
fn bump_meeting_revision(
    tx: &rusqlite::Transaction<'_>,
    meeting_id: i64,
) -> Result<(), McpError> {
    tx.execute(
        "UPDATE meetings SET sync_version = sync_version + 1, dirty = 1, updated_at = ?2 \
         WHERE id = ?1",
        rusqlite::params![meeting_id, now_ms()],
    )
    .map_err(query_err)?;
    Ok(())
}

/// Map one participant row to its JSON shape: who they are, whether they spoke,
/// and whether they are a real person or a shared account.
fn attendee_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<serde_json::Value> {
    Ok(serde_json::json!({
        "personId": row.get::<_, i64>(0)?,
        "name": row.get::<_, String>(1)?,
        "spoke": row.get::<_, i64>(2)? != 0,
        "kind": row.get::<_, String>(3)?,
    }))
}

/// Map one transcript row to the JSON shape exposed to MCP consumers.
fn segment_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<serde_json::Value> {
    Ok(serde_json::json!({
        "startMs": row.get::<_, i64>(0)?,
        "endMs": row.get::<_, i64>(1)?,
        "speaker": row.get::<_, String>(2)?,
        "isOverlapping": row.get::<_, bool>(3)?,
        "text": row.get::<_, String>(4)?,
    }))
}

fn collect_segments(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<serde_json::Value>, McpError> {
    stmt.query_map(params, segment_row)
        .map_err(query_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(query_err)
}

/// Default directory the Windows installer puts `Listen.exe` and the sibling
/// MCP server into; `KIWORD_LISTEN_APP_DIR` wins for tests and portable setups.
fn default_app_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(APP_DIR_ENV) {
        return PathBuf::from(dir);
    }
    dirs::data_local_dir()
        .map(|d| d.join(APP_DIR_NAME))
        .unwrap_or_else(|| PathBuf::from(APP_DIR_NAME))
}

fn app_is_installed_in(app_dir: &Path) -> bool {
    app_dir.join("Listen.exe").exists() || app_dir.join("kiword-listen-mcp-server.exe").exists()
}

/// The schema version the MCP server understands. It mirrors handy_core's
/// migration count: the server never migrates, so anything older is refused.
const LATEST_SCHEMA_VERSION: i64 = 2;

/// True when the database predates the current schema version, i.e. a
/// migration has not finished (or never ran). It would fail on versioned
/// queries, so it is refused with the upgrade guidance the app shows. A
/// database without a `people` table is left to the per-tool checks so the
/// existing "no such table" guidance stays.
fn schema_is_outdated(db_path: &Path) -> bool {
    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return false;
    };
    let has_people: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'people')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if !has_people {
        return false;
    }
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap_or(0);
    user_version < LATEST_SCHEMA_VERSION
}

/// Installation readiness. A missing database is blamed on the app only when
/// the app is also absent; an existing compatible database is ready even when
/// the default install folder is missing (portable installs pass `--db`).
fn detect_install_state(db_path: &Path, app_dir: &Path) -> InstallState {
    if !db_path.exists() {
        return if app_is_installed_in(app_dir) {
            InstallState::DbMissing
        } else {
            InstallState::AppMissing
        };
    }
    if schema_is_outdated(db_path) {
        InstallState::SchemaOld
    } else {
        InstallState::Ready
    }
}

fn install_guidance(state: InstallState, db_path: &Path, app_dir: &Path) -> InstallGuidance {
    let message = match state {
        InstallState::Ready => "Kiword Listen is installed and listen.db is ready.".to_string(),
        InstallState::AppMissing => "Kiword Listen is not installed. Install it, open it once, then retry.".to_string(),
        InstallState::DbMissing => format!(
            "Kiword Listen is installed but listen.db does not exist at {}. Open Kiword Listen \
             once so it creates its data, then retry.",
            db_path.display()
        ),
        InstallState::SchemaOld => "this listen.db has not been upgraded to the current schema \
             version. Open Kiword Listen once so it finishes migrating, then retry."
            .to_string(),
    };
    InstallGuidance {
        state,
        message,
        install_command: INSTALL_COMMAND,
        download_url: DOWNLOAD_URL,
        website_url: WEBSITE_URL,
        repository_url: REPOSITORY_URL,
        app_dir: app_dir.display().to_string(),
        db_path: db_path.display().to_string(),
    }
}

/// Pick the install path: `download` always opens the product site, `auto`
/// prefers winget only on Windows when winget is present.
fn plan_install(method: InstallMethod, windows: bool, winget_available: bool) -> InstallVia {
    match method {
        InstallMethod::Auto if windows && winget_available => InstallVia::Winget,
        _ => InstallVia::DownloadPage,
    }
}

/// Result payload of `install_listen`, shared with the unit tests so they can
/// assert the shape without opening a browser or running winget.
fn install_result(via: InstallVia, started: bool, failure: Option<&str>) -> serde_json::Value {
    let next_steps = match (started, via) {
        (true, InstallVia::Winget) => "Winget is installing Kiword Listen (approve any Windows \
             prompt). Ask the user to open Kiword Listen once, then retry the original tool call.",
        (true, InstallVia::DownloadPage) => "The download page is open in the browser. Ask the user \
             to install Kiword Listen and open it once, then retry the original tool call.",
        (false, _) => "Could not start the installer automatically. Ask the user to run `winget \
             install --id Kiword.Listen -e` or download from https://www.kiword.app/listen.",
    };
    serde_json::json!({
        "started": started,
        "via": via,
        "nextSteps": next_steps,
        "installCommand": INSTALL_COMMAND,
        "downloadUrl": DOWNLOAD_URL,
        "websiteUrl": WEBSITE_URL,
        "repositoryUrl": REPOSITORY_URL,
        "message": failure.unwrap_or_default(),
    })
}

#[cfg(windows)]
fn hide_console_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console_window(_cmd: &mut Command) {}

fn winget_available() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let mut cmd = Command::new("winget");
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console_window(&mut cmd);
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// Spawn winget detached: the install needs UAC and can take minutes, so the
/// tool call returns immediately and the agent re-checks `get_app_status`.
fn spawn_winget_install() -> std::io::Result<()> {
    let mut cmd = Command::new("winget");
    cmd.args([
        "install",
        "--id",
        "Kiword.Listen",
        "-e",
        "--accept-package-agreements",
        "--accept-source-agreements",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    hide_console_window(&mut cmd);
    cmd.spawn().map(|_| ())
}

fn open_download_page() -> std::io::Result<()> {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", WEBSITE_URL]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(WEBSITE_URL);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(WEBSITE_URL);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console_window(&mut cmd);
    cmd.spawn().map(|_| ())
}

/// Resolve the database location: `--db <path>` / `--db=<path>` wins, else
/// fall back to the standard per-user app data dir of the main app. Portable
/// installs of the main app must pass --db explicitly (written into the
/// Claude Desktop config by the one-click connect feature).
fn resolve_db_path() -> PathBuf {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--db") {
        if let Some(path) = args.get(pos + 1) {
            return PathBuf::from(path);
        }
    }
    if let Some(arg) = args.iter().find(|a| a.starts_with("--db=")) {
        return PathBuf::from(&arg[5..]);
    }
    let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    path.push(APP_IDENTIFIER);
    path.push("listen.db");
    path
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db_path = resolve_db_path();
    // Lifecycle markers on stderr: Claude Desktop captures them in its
    // per-server log, so a vanished process (killed externally) is
    // distinguishable from a clean exit on EOF.
    eprintln!(
        "[kiword-listen-mcp-server] v{} pid={} starting, db={}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        db_path.display()
    );
    let server = ListenServer::new(db_path);
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    eprintln!("[kiword-listen-mcp-server] exited cleanly (stdin closed by client)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Minimal Listen schema mirror: the same objects handy_core builds from
    /// its baseline (`people` instead of `speakers`, identifiers, participants,
    /// voice clusters, the resolved segment view, FTS5 + sync triggers).
    const SCHEMA_SQL: &str = "
        CREATE TABLE entities (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            entity_type TEXT NOT NULL CHECK (entity_type IN ('folder', 'person', 'company')),
            name TEXT NOT NULL,
            metadata TEXT,
            UNIQUE (entity_type, name)
        );
        CREATE TABLE meetings (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            uuid TEXT UNIQUE,
            mode TEXT NOT NULL,
            title TEXT NOT NULL,
            started_at INTEGER NOT NULL,
            ended_at INTEGER,
            deleted_at INTEGER,
            created_at INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0,
            sync_version INTEGER NOT NULL DEFAULT 1,
            dirty INTEGER NOT NULL DEFAULT 1,
            remote_version TEXT,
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
            INSERT INTO segments_fts(segments_fts, rowid, text) VALUES ('delete', old.id, old.text);
        END;
        CREATE TRIGGER segments_fts_update AFTER UPDATE OF text ON segments BEGIN
            INSERT INTO segments_fts(segments_fts, rowid, text) VALUES ('delete', old.id, old.text);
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
        CREATE VIEW resolved_listen_segments AS
        SELECT s.id, s.meeting_id, s.start_ms, s.end_ms, s.text, s.chapter_title, s.is_overlapping,
               CASE WHEN c.cluster_key IS NULL THEN u.name
                    ELSE COALESCE(p.name, 'Speaker ' || c.display_index) END AS speaker_name,
               CASE WHEN c.cluster_key IS NULL THEN s.speaker_label END AS legacy_label
        FROM segments s
        LEFT JOIN meeting_speakers c ON c.meeting_id = s.meeting_id AND c.cluster_key = s.cluster_key
        LEFT JOIN people p ON p.id = c.speaker_id
        LEFT JOIN people u ON u.id = s.speaker_id;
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
        -- Tombstoned meetings drop out of every task view, like the app.
        JOIN meetings m ON m.id = t.meeting_id AND m.deleted_at IS NULL
        LEFT JOIN people ap ON ap.id = t.assignee_id
        LEFT JOIN meeting_speakers ao ON ao.meeting_id = t.meeting_id AND ao.cluster_key = t.assignee_cluster_key
        LEFT JOIN meeting_speakers ac ON ac.meeting_id = ao.meeting_id AND ac.cluster_key = COALESCE(ao.merged_into, ao.cluster_key)
        LEFT JOIN people acp ON acp.id = ac.speaker_id
        LEFT JOIN people rp ON rp.id = t.requester_id
        LEFT JOIN meeting_speakers ro ON ro.meeting_id = t.meeting_id AND ro.cluster_key = t.requester_cluster_key
        LEFT JOIN meeting_speakers rc ON rc.meeting_id = ro.meeting_id AND rc.cluster_key = COALESCE(ro.merged_into, ro.cluster_key)
        LEFT JOIN people rcp ON rcp.id = rc.speaker_id;
        -- The mirror is stamped at the version the server accepts (task 4.3);
        -- anything older is refused by schema_is_outdated.
        PRAGMA user_version = 2;
    ";

    /// Unique temp db path per call so tests never share state.
    fn temp_db_path(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "kiword-mcp-test-{tag}-{}-{n}.db",
            std::process::id()
        ))
    }

    /// Temp app install directory; `installed` drops a marker `Listen.exe`
    /// like the Windows installer does.
    fn temp_app_dir(tag: &str, installed: bool) -> PathBuf {
        let dir = temp_db_path(tag).with_extension("app");
        std::fs::create_dir_all(&dir).expect("create temp app dir");
        if installed {
            std::fs::write(dir.join("Listen.exe"), b"").expect("write app marker");
        }
        dir
    }

    /// Create a Listen-schema database at a fresh temp path and seed it.
    fn seeded_db(tag: &str, seed: impl FnOnce(&Connection)) -> PathBuf {
        let path = temp_db_path(tag);
        let conn = Connection::open(&path).expect("create temp db");
        conn.execute_batch(SCHEMA_SQL).expect("apply schema");
        seed(&conn);
        path
    }

    fn insert_meeting(
        conn: &Connection,
        mode: &str,
        started_at: i64,
        ended_at: Option<i64>,
    ) -> i64 {
        insert_meeting_titled(conn, mode, "Meeting", started_at, ended_at)
    }

    fn insert_meeting_titled(
        conn: &Connection,
        mode: &str,
        title: &str,
        started_at: i64,
        ended_at: Option<i64>,
    ) -> i64 {
        // Stamp a stable uuid like the migration backfill does; the overview
        // tool reads it to name the attachment directory.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let uuid = format!("00000000-0000-4000-8000-{:012}", NEXT.fetch_add(1, Ordering::SeqCst));
        conn.execute(
            "INSERT INTO meetings (uuid, mode, title, started_at, ended_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![uuid, mode, title, started_at, ended_at],
        )
        .expect("insert meeting");
        conn.last_insert_rowid()
    }

    /// Write one of the AI-owned / scratchpad TEXT columns directly, as the
    /// main app would.
    fn set_meeting_text(conn: &Connection, column: &str, meeting_id: i64, value: Option<&str>) {
        // Test-only fixed column names.
        assert!(matches!(column, "user_scratchpad" | "enhanced_summary"));
        conn.execute(
            &format!("UPDATE meetings SET {column} = ?1 WHERE id = ?2"),
            rusqlite::params![value, meeting_id],
        )
        .expect("update meeting column");
    }

    fn person_id(conn: &Connection, name: &str) -> i64 {
        conn.execute("INSERT INTO people (name) VALUES (?1)", [name]).expect("insert person");
        conn.last_insert_rowid()
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_segment(
        conn: &Connection,
        meeting_id: i64,
        start_ms: i64,
        end_ms: i64,
        text: &str,
        speaker_label: Option<&str>,
        speaker_id: Option<i64>,
    ) {
        conn.execute(
            "INSERT INTO segments (meeting_id, speaker_id, speaker_label, start_ms, end_ms, text, is_overlapping) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            rusqlite::params![meeting_id, speaker_id, speaker_label, start_ms, end_ms, text],
        )
        .expect("insert segment");
    }

    /// Unwrap the single text content block of a tool result into JSON.
    fn content_json(result: CallToolResult) -> serde_json::Value {
        match result.content.first() {
            Some(ContentBlock::Text(text)) => {
                serde_json::from_str(&text.text).expect("tool text is JSON")
            }
            other => panic!("expected a text content block, got {other:?}"),
        }
    }

    fn transcript_json(server: &ListenServer, minutes: Option<i64>) -> serde_json::Value {
        let result = server
            .get_live_transcript(Parameters(TranscriptRequest { minutes }))
            .expect("get_live_transcript should succeed");
        content_json(result)
    }

    fn participants_json(server: &ListenServer) -> serde_json::Value {
        let result = server
            .get_active_participants()
            .expect("get_active_participants should succeed");
        content_json(result)
    }

    fn list_json(server: &ListenServer, req: ListMeetingsRequest) -> serde_json::Value {
        content_json(
            server
                .list_meetings(Parameters(req))
                .expect("list_meetings should succeed"),
        )
    }

    fn search_json(server: &ListenServer, req: SearchMeetingsRequest) -> serde_json::Value {
        content_json(
            server
                .search_meetings(Parameters(req))
                .expect("search_meetings should succeed"),
        )
    }

    fn overview_json(server: &ListenServer, meeting_id: i64) -> serde_json::Value {
        content_json(
            server
                .get_meeting_overview(Parameters(OverviewRequest { meeting_id }))
                .expect("get_meeting_overview should succeed"),
        )
    }

    fn segments_json(server: &ListenServer, req: TranscriptSegmentRequest) -> serde_json::Value {
        content_json(
            server
                .get_transcript_segment(Parameters(req))
                .expect("get_transcript_segment should succeed"),
        )
    }

    /// One action item with only the fields under test.
    fn item(task: &str, assignee: Option<&str>, status: ActionItemStatus) -> ActionItem {
        ActionItem {
            task: task.to_string(),
            assignee: assignee.map(|name| PersonRef::Name(name.to_string())),
            assignees: None,
            requester: None,
            due: None,
            status,
        }
    }

    fn write_items(server: &ListenServer, meeting_id: i64, items: Vec<ActionItem>) -> serde_json::Value {
        content_json(
            server
                .write_meeting_action_items(Parameters(WriteActionItemsRequest { meeting_id, items }))
                .expect("write_meeting_action_items should succeed"),
        )
    }

    /// Read the (id, item_key) pairs the MCP server wrote, oldest id first.
    fn task_rows(path: &std::path::Path) -> Vec<(i64, String)> {
        let conn = Connection::open(path).expect("reopen temp db");
        let mut stmt = conn.prepare("SELECT id, item_key FROM tasks ORDER BY id").expect("prepare");
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect")
    }

    fn id_of_key(rows: &[(i64, String)], needle: &str) -> i64 {
        rows.iter()
            .find(|(_, key)| key.starts_with(needle))
            .map(|(id, _)| *id)
            .unwrap_or_else(|| panic!("no task key starts with {needle:?} in {rows:?}"))
    }

    /// Snapshot the sync-tracking columns (sync_version, dirty, updated_at)
    /// of one meeting row.
    fn meeting_revision(path: &std::path::Path, meeting_id: i64) -> (i64, i64, i64) {
        let conn = Connection::open(path).expect("reopen temp db");
        conn.query_row(
            "SELECT sync_version, dirty, updated_at FROM meetings WHERE id = ?1",
            [meeting_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("read meeting revision")
    }

    /// Add a person identifier (name/email/...) as the app would.
    fn add_identifier(conn: &Connection, person_id: i64, kind: &str, value: &str) {
        conn.execute(
            "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen) \
             VALUES (?1, ?2, ?3, 'manual', 0)",
            rusqlite::params![person_id, kind, value],
        )
        .expect("insert identifier");
    }

    /// Record a participation as the app's auto-naming writes it.
    fn add_participant(conn: &Connection, meeting_id: i64, person_id: i64, spoke: bool) {
        conn.execute(
            "INSERT OR REPLACE INTO meeting_participants \
             (meeting_id, person_id, spoke, source) VALUES (?1, ?2, ?3, 'roster')",
            rusqlite::params![meeting_id, person_id, if spoke { 1 } else { 0 }],
        )
        .expect("insert participant");
    }

    /// Upsert a company row as the app's email-domain derivation writes it.
    fn add_company(conn: &Connection, domain: &str, name: &str, notes: Option<&str>) {
        conn.execute(
            "INSERT INTO companies (domain, name, notes, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 0, 0)",
            rusqlite::params![domain, name, notes],
        )
        .expect("insert company");
    }

    fn action_items_json(server: &ListenServer, req: ListActionItemsRequest) -> serde_json::Value {
        content_json(
            server
                .list_action_items(Parameters(req))
                .expect("list_action_items should succeed"),
        )
    }

    fn person_json(server: &ListenServer, person: PersonRef) -> serde_json::Value {
        content_json(
            server
                .get_person(Parameters(PersonOverviewRequest { person }))
                .expect("get_person should succeed"),
        )
    }

    fn company_json(server: &ListenServer, company: &str) -> serde_json::Value {
        content_json(
            server
                .get_company(Parameters(CompanyOverviewRequest {
                    company: company.to_string(),
                }))
                .expect("get_company should succeed"),
        )
    }

    #[test]
    fn live_transcript_prefers_the_active_meeting() {
        let now = now_ms();
        let path = seeded_db("active-preferred", |conn| {
            let done = insert_meeting(conn, "meeting", now - 3_600_000, Some(now - 1_800_000));
            insert_segment(
                conn,
                done,
                now - 2_000_000,
                now - 1_970_000,
                "old completed",
                Some("Alice"),
                None,
            );
            let active = insert_meeting(conn, "meeting", now - 600_000, None);
            insert_segment(
                conn,
                active,
                now - 120_000,
                now - 90_000,
                "live words",
                Some("Bob"),
                None,
            );
        });
        let server = ListenServer::new(path);

        let value = transcript_json(&server, None);

        assert_eq!(value["meetingInProgress"], serde_json::json!(true));
        let segments = value["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["text"], serde_json::json!("live words"));
        assert_eq!(segments[0]["speaker"], serde_json::json!("Bob"));
        assert_eq!(segments[0]["startMs"], serde_json::json!(now - 120_000));
    }

    #[test]
    fn live_transcript_without_active_meeting_uses_recent_completed_meetings() {
        let now = now_ms();
        let path = seeded_db("recent-completed", |conn| {
            let done = insert_meeting(conn, "meeting", now - 3_600_000, Some(now - 600_000));
            insert_segment(
                conn,
                done,
                now - 300_000,
                now - 280_000,
                "recent",
                Some("Alice"),
                None,
            );
            insert_segment(
                conn,
                done,
                now - 30_000_000,
                now - 29_800_000,
                "ancient",
                Some("Alice"),
                None,
            );
            // A recent dictation row must never appear as meeting content.
            let dictation = insert_meeting(conn, "dictation", now - 300_000, Some(now - 240_000));
            insert_segment(
                conn,
                dictation,
                now - 200_000,
                now - 180_000,
                "dictated",
                Some("Alice"),
                None,
            );
        });
        let server = ListenServer::new(path);

        let value = transcript_json(&server, Some(10));

        assert_eq!(value["meetingInProgress"], serde_json::json!(false));
        assert_eq!(value["minutes"], serde_json::json!(10));
        let segments = value["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["text"], serde_json::json!("recent"));
    }

    #[test]
    fn participants_distinguish_empty_active_meeting_from_none() {
        let now = now_ms();
        let path = seeded_db("participants", |_| {});
        let server = ListenServer::new(path.clone());
        let conn = Connection::open(&path).expect("reopen temp db");

        // No rows at all: no active meeting.
        let value = participants_json(&server);
        assert_eq!(value["meetingInProgress"], serde_json::json!(false));
        assert_eq!(value["participants"], serde_json::json!([]));

        // An active lecture does not count as a meeting in progress.
        let _lecture = insert_meeting(&conn, "lecture", now - 300_000, None);
        let value = participants_json(&server);
        assert_eq!(value["meetingInProgress"], serde_json::json!(false));
        assert_eq!(value["participants"], serde_json::json!([]));

        // Active Meeting with no speech yet: in progress, empty roster.
        let active = insert_meeting(&conn, "meeting", now - 60_000, None);
        let value = participants_json(&server);
        assert_eq!(value["meetingInProgress"], serde_json::json!(true));
        assert_eq!(value["participants"], serde_json::json!([]));

        // Persisted segments populate the roster with label and speaker
        // fallbacks intact (Unknown Speaker handling).
        insert_segment(&conn, active, now - 50_000, now - 40_000, "hello", Some("Alice"), None);
        let bob = person_id(&conn, "Bob");
        insert_segment(&conn, active, now - 30_000, now - 20_000, "hi", None, Some(bob));
        insert_segment(&conn, active, now - 15_000, now - 10_000, "...", None, None);
        let value = participants_json(&server);
        assert_eq!(value["meetingInProgress"], serde_json::json!(true));
        assert_eq!(
            value["participants"],
            serde_json::json!([
                {"name": "Alice", "personId": null},
                {"name": "Bob", "personId": bob},
                {"name": "Unknown Speaker", "personId": null}
            ])
        );
    }

    #[test]
    fn missing_database_is_an_explicit_structured_error() {
        let path = temp_db_path("missing");
        let _ = std::fs::remove_file(&path);
        let app_dir = temp_app_dir("missing-app", false);
        let server = ListenServer::with_app_dir(path, app_dir);

        let err = server
            .get_live_transcript(Parameters(TranscriptRequest { minutes: None }))
            .expect_err("missing db must fail");
        let guidance: serde_json::Value =
            serde_json::from_str(&err.message).expect("missing-db error is JSON");
        assert_eq!(guidance["state"], "app_missing");
        assert_eq!(guidance["installCommand"], INSTALL_COMMAND);
        assert_eq!(guidance["downloadUrl"], DOWNLOAD_URL);
        assert_eq!(guidance["websiteUrl"], WEBSITE_URL);
        assert_eq!(guidance["repositoryUrl"], REPOSITORY_URL);

        let err = server.get_active_participants().expect_err("missing db must fail");
        let guidance: serde_json::Value =
            serde_json::from_str(&err.message).expect("missing-db error is JSON");
        assert_eq!(guidance["state"], "app_missing");
    }

    #[test]
    fn installed_app_without_database_reports_db_missing() {
        let path = temp_db_path("no-db");
        let _ = std::fs::remove_file(&path);
        let app_dir = temp_app_dir("installed-app", true);
        let server = ListenServer::with_app_dir(path, app_dir);

        let err = server
            .list_meetings(Parameters(ListMeetingsRequest {
                start_date: None,
                end_date: None,
                status: None,
                mode: None,
                folder_id: None,
                person: None,
                limit: None,
                offset: None,
            }))
            .expect_err("missing db must fail");
        let guidance: serde_json::Value =
            serde_json::from_str(&err.message).expect("missing-db error is JSON");
        assert_eq!(guidance["state"], "db_missing");
        assert!(guidance["message"]
            .as_str()
            .expect("message string")
            .contains("Open Kiword Listen once"));
    }

    #[test]
    fn detect_install_state_covers_all_four_states() {
        let app = temp_app_dir("detect-installed", true);
        let missing_app = temp_app_dir("detect-missing", false);
        let missing_db = temp_db_path("detect-db");
        let _ = std::fs::remove_file(&missing_db);

        assert_eq!(detect_install_state(&missing_db, &missing_app), InstallState::AppMissing);
        assert_eq!(detect_install_state(&missing_db, &app), InstallState::DbMissing);

        let db = seeded_db("detect-ready", |_| {});
        assert_eq!(detect_install_state(&db, &missing_app), InstallState::Ready);

        let old = temp_db_path("detect-old");
        let conn = Connection::open(&old).expect("create old db");
        conn.execute_batch(
            "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE);",
        )
        .expect("old schema");
        drop(conn);
        assert_eq!(detect_install_state(&old, &app), InstallState::SchemaOld);
    }

    #[test]
    fn get_app_status_reports_state_and_install_paths() {
        let db = seeded_db("status-ready", |_| {});
        let app = temp_app_dir("status-ready-app", true);
        let server = ListenServer::with_app_dir(db, app);
        let value = content_json(server.get_app_status().expect("get_app_status should succeed"));
        assert_eq!(value["state"], "ready");
        assert_eq!(value["installCommand"], INSTALL_COMMAND);
        assert_eq!(value["downloadUrl"], DOWNLOAD_URL);
        assert_eq!(value["websiteUrl"], WEBSITE_URL);
        assert_eq!(value["repositoryUrl"], REPOSITORY_URL);

        let missing_db = temp_db_path("status-missing");
        let _ = std::fs::remove_file(&missing_db);
        let missing = ListenServer::with_app_dir(missing_db, temp_app_dir("status-missing-app", false));
        let value = content_json(missing.get_app_status().expect("get_app_status should succeed"));
        assert_eq!(value["state"], "app_missing");
        assert_eq!(value["installCommand"], INSTALL_COMMAND);
        assert_eq!(value["downloadUrl"], DOWNLOAD_URL);
        assert_eq!(value["websiteUrl"], WEBSITE_URL);
        assert_eq!(value["repositoryUrl"], REPOSITORY_URL);
    }

    #[test]
    fn install_plan_prefers_winget_then_falls_back_to_download_page() {
        use InstallMethod::{Auto, Download};
        assert_eq!(plan_install(Auto, true, true), InstallVia::Winget);
        assert_eq!(plan_install(Auto, true, false), InstallVia::DownloadPage);
        assert_eq!(plan_install(Auto, false, true), InstallVia::DownloadPage);
        assert_eq!(plan_install(Download, true, true), InstallVia::DownloadPage);
    }

    #[test]
    fn install_result_payload_carries_via_and_links() {
        let value = install_result(InstallVia::Winget, true, None);
        assert_eq!(value["started"], true);
        assert_eq!(value["via"], "winget");
        assert_eq!(value["installCommand"], INSTALL_COMMAND);
        assert!(value["nextSteps"]
            .as_str()
            .expect("next steps")
            .contains("open Kiword Listen once"));

        let value = install_result(InstallVia::DownloadPage, true, None);
        assert_eq!(value["via"], "download-page");
        assert!(value["nextSteps"]
            .as_str()
            .expect("next steps")
            .contains("download page"));

        let value = install_result(InstallVia::DownloadPage, false, Some("boom"));
        assert_eq!(value["started"], false);
        assert_eq!(value["message"], "boom");
        assert!(value["nextSteps"]
            .as_str()
            .expect("next steps")
            .contains(INSTALL_COMMAND));
    }

    #[test]
    fn server_instructions_name_the_install_prerequisite() {
        let server = ListenServer::new(temp_db_path("instructions"));
        let info = server.get_info();
        let instructions = info.instructions.expect("instructions are set");
        assert!(instructions.contains("app_missing"));
        assert!(instructions.contains(INSTALL_COMMAND));
        assert!(instructions.contains(WEBSITE_URL));
        assert!(instructions.contains(DOWNLOAD_URL));
    }

    #[test]
    fn database_without_schema_is_a_tool_error() {
        // A zero-byte listen.db opens read-only but has no tables to query.
        let path = temp_db_path("no-schema");
        std::fs::File::create(&path).expect("create empty db file");
        let server = ListenServer::new(path);

        let err = server
            .get_live_transcript(Parameters(TranscriptRequest { minutes: None }))
            .expect_err("missing schema must fail");
        assert!(format!("{err}").to_lowercase().contains("no such table"));

        let err = server
            .get_active_participants()
            .expect_err("missing schema must fail");
        assert!(format!("{err}").to_lowercase().contains("no such table"));
    }

    #[test]
    fn an_unfinished_migration_is_rejected_with_upgrade_guidance() {
        // A database stamped below the current schema version -- mid-upgrade
        // or never migrated -- would fail on versioned queries; the server
        // must refuse it with the upgrade message instead. A missing `people`
        // table still falls through to the per-tool "no such table" guidance.
        let path = temp_db_path("unfinished-migration");
        let conn = Connection::open(&path).expect("create temp db");
        conn.execute_batch(
            "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE); \
             CREATE TABLE meetings (id INTEGER PRIMARY KEY, mode TEXT, title TEXT, \
             started_at INTEGER, ended_at INTEGER); \
             PRAGMA user_version = 1;",
        )
        .expect("mid-migration schema");
        drop(conn);
        assert_eq!(
            detect_install_state(&path, &temp_app_dir("unfinished-migration-app", true)),
            InstallState::SchemaOld
        );

        let server = ListenServer::new(path);
        let err = server
            .list_meetings(Parameters(ListMeetingsRequest {
                start_date: None,
                end_date: None,
                status: None,
                mode: None,
                folder_id: None,
                person: None,
                limit: None,
                offset: None,
            }))
            .expect_err("unfinished migration must fail");
        let msg = format!("{err}").to_lowercase();
        assert!(msg.contains("schema version"), "{err}");
        assert!(msg.contains("migrating"), "{err}");
    }

    #[test]
    fn tombstoned_meetings_drop_out_of_details_search_and_rollups() {
        // -- Task 4.3: a deleted meeting vanishes from every MCP read path
        // while its rows stay on disk for the desktop app.
        let now = now_ms();
        let mut live_id = 0i64;
        let mut gone_id = 0i64;
        let path = seeded_db("tombstoned-visibility", |conn| {
            live_id = insert_meeting_titled(conn, "meeting", "Live Meeting", now - 600_000, Some(now - 300_000));
            gone_id = insert_meeting_titled(conn, "meeting", "Deleted Meeting", now - 1_800_000, Some(now - 1_200_000));
            conn.execute(
                "UPDATE meetings SET uuid = ?1 WHERE id = ?2",
                rusqlite::params!["11111111-1111-4111-8111-111111111111", gone_id],
            )
            .expect("stamp meeting uuid");
            // The deleted meeting's segment lands inside a 10-minute window.
            insert_segment(conn, gone_id, now - 300_000, now - 290_000, "deleted transcript text", Some("Alice"), None);
            insert_segment(conn, live_id, now - 100_000, now - 90_000, "live transcript text", Some("Alice"), None);
            let alice = person_id(conn, "Alice");
            let bob = person_id(conn, "Bob");
            conn.execute(
                "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen) \
                 VALUES (?1, 'email', 'alice@corp.example', 'manual', 0)",
                rusqlite::params![alice],
            )
            .expect("insert email");
            conn.execute(
                "INSERT INTO meeting_participants (meeting_id, person_id, spoke, source) \
                 VALUES (?1, ?2, 1, 'voice'), (?3, ?2, 1, 'voice'), (?1, ?4, 1, 'voice')",
                rusqlite::params![gone_id, alice, live_id, bob],
            )
            .expect("insert participants");
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, status, position) \
                 VALUES (?1, 'k', 'follow up', 'open', 0)",
                rusqlite::params![gone_id],
            )
            .expect("insert task");
            set_meeting_text(conn, "user_scratchpad", gone_id, Some("deleted scratchpad note"));
            // Tombstone one meeting, as the desktop app's delete flow does.
            conn.execute(
                "UPDATE meetings SET deleted_at = ?1 WHERE id = ?2",
                rusqlite::params![now, gone_id],
            )
            .expect("tombstone meeting");
        });
        let server = ListenServer::new(path);

        // Listing hides it; the surviving meeting keeps its segment count.
        let meetings = list_json(
            &server,
            ListMeetingsRequest {
                start_date: None,
                end_date: None,
                status: None,
                mode: None,
                folder_id: None,
                person: None,
                limit: None,
                offset: None,
            },
        );
        let rows = meetings["meetings"].as_array().expect("meetings array");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["title"], serde_json::json!("Live Meeting"));
        assert_eq!(rows[0]["segmentCount"], serde_json::json!(1));

        // Details and transcript access are explicit not-found errors.
        let err = server
            .get_meeting_overview(Parameters(OverviewRequest { meeting_id: gone_id }))
            .expect_err("tombstoned overview must fail");
        assert!(format!("{err}").contains("not found"), "{err}");
        let err = server
            .get_transcript_segment(Parameters(TranscriptSegmentRequest {
                meeting_id: gone_id,
                speaker_name: None,
                time_range: None,
                keyword: None,
            }))
            .expect_err("tombstoned transcript must fail");
        assert!(format!("{err}").contains("not found"), "{err}");

        // Full-text search only surfaces the surviving meeting.
        let value = search_json(
            &server,
            SearchMeetingsRequest {
                query: "transcript".into(),
                scope: None,
                limit: None,
            },
        );
        let hits = value["results"].as_array().expect("results array");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["meetingId"], serde_json::json!(live_id));
        assert_eq!(hits[0]["title"], serde_json::json!("Live Meeting"));

        // Scratchpad LIKE search misses the tombstone.
        let hits = server
            .search_meeting_column("scratchpad", "user_scratchpad", 10)
            .expect("scratchpad search should succeed");
        assert!(hits.is_empty());

        // Task rollups drop the tombstoned meeting's items.
        let items = action_items_json(
            &server,
            ListActionItemsRequest {
                assignee: None,
                requester: None,
                status: None,
                since: None,
                limit: None,
            },
        );
        assert!(items["actionItems"].as_array().expect("actionItems array").is_empty());

        // Person and company rollups keep only the live meeting.
        let person = person_json(&server, PersonRef::Name("Alice".into()));
        let person_meetings = person["recentMeetings"].as_array().expect("meetings");
        assert_eq!(person_meetings.len(), 1);
        assert_eq!(person_meetings[0]["title"], "Live Meeting");
        assert_eq!(person["openActionItems"].as_array().expect("items").len(), 0);
        assert_eq!(person["coAttendees"].as_array().expect("co-attendees").len(), 0);
        let company = company_json(&server, "corp.example");
        assert_eq!(company["meetings"].as_array().expect("meetings").len(), 1);
        assert_eq!(company["openActionItems"].as_array().expect("items").len(), 0);

        // The live timeline keeps only its own segments.
        let transcript = transcript_json(&server, Some(10));
        let segments = transcript["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["text"], serde_json::json!("live transcript text"));
    }

    #[test]
    fn attachment_enumeration_follows_the_meeting_uuid_directory() {
        // -- Task 4.3: the overview lists files from attachments/<uuid>/, the
        // layout the desktop app writes, not the legacy per-id directory.
        let now = now_ms();
        let mut meeting_id = 0i64;
        let path = seeded_db("uuid-attachments", |conn| {
            meeting_id = insert_meeting(conn, "meeting", now - 600_000, Some(now - 300_000));
            conn.execute(
                "UPDATE meetings SET uuid = ?1 WHERE id = ?2",
                rusqlite::params!["22222222-2222-4222-8222-222222222222", meeting_id],
            )
            .expect("stamp meeting uuid");
            insert_segment(conn, meeting_id, now - 500_000, now - 490_000, "first", Some("Alice"), None);
            insert_segment(conn, meeting_id, now - 400_000, now - 390_000, "second", Some("Alice"), None);
        });
        let uuid = "22222222-2222-4222-8222-222222222222";
        let root = attachment_root(&path).expect("attachment root");
        let uuid_dir = root.join(uuid);
        std::fs::create_dir_all(&uuid_dir).expect("create uuid attachment dir");
        std::fs::write(uuid_dir.join("note.png"), b"png").expect("write uuid attachment");
        // A legacy id-keyed directory must no longer be picked up.
        let legacy_dir = root.join(meeting_id.to_string());
        std::fs::create_dir_all(&legacy_dir).expect("create legacy attachment dir");
        std::fs::write(legacy_dir.join("legacy.png"), b"png").expect("write legacy attachment");
        let server = ListenServer::new(path);

        let overview = overview_json(&server, meeting_id);
        let attachments = overview["attachments"].as_array().expect("attachments array");
        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0]["fileName"], serde_json::json!("note.png"));
        let listed = attachments[0]["path"].as_str().expect("path string");
        assert!(listed.contains(uuid), "{listed}");
        assert!(listed.ends_with("note.png"), "{listed}");
        assert_eq!(overview["segmentCount"], serde_json::json!(2));
    }

    #[test]
    fn queries_leave_the_database_untouched() {
        let now = now_ms();
        let path = seeded_db("read-only", |conn| {
            let active = insert_meeting(conn, "meeting", now - 60_000, None);
            insert_segment(
                conn,
                active,
                now - 50_000,
                now - 40_000,
                "kept",
                Some("Alice"),
                None,
            );
        });

        let server = ListenServer::new(path.clone());
        let _ = transcript_json(&server, None);
        let _ = participants_json(&server);

        let conn = Connection::open(&path).expect("reopen temp db");
        let meetings: i64 = conn
            .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
            .expect("count meetings");
        let segments: i64 = conn
            .query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0))
            .expect("count segments");
        let text: String = conn
            .query_row("SELECT text FROM segments LIMIT 1", [], |r| r.get(0))
            .expect("segment text");
        assert_eq!((meetings, segments), (1, 1));
        assert_eq!(text, "kept");
    }

    #[test]
    fn exposes_exactly_fourteen_tools() {
        let tools = ListenServer::tool_router().list_all();
        assert_eq!(tools.len(), 14);
        let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
        assert!(names.contains(&"get_company".to_string()));
        assert!(names.contains(&"search_people".to_string()));
        assert!(names.contains(&"get_app_status".to_string()));
        assert!(names.contains(&"install_listen".to_string()));
        // Writing stays reserved for the two AI-workflow tools.
        let mut write_tools: Vec<String> = names
            .iter()
            .filter(|name| name.starts_with("write_"))
            .cloned()
            .collect();
        write_tools.sort();
        assert_eq!(
            write_tools,
            vec!["write_meeting_action_items", "write_meeting_summary"]
        );
    }

    #[test]
    fn list_action_items_defaults_to_open_and_orders_newest_meeting_first() {
        let now = now_ms();
        let mut ids: Vec<i64> = Vec::new();
        let path = seeded_db("action-items-open", |conn| {
            let ada = person_id(conn, "Ada");
            let older = insert_meeting_titled(
                conn,
                "meeting",
                "Older",
                now - 7_200_000,
                Some(now - 3_600_000),
            );
            let newer = insert_meeting_titled(
                conn,
                "meeting",
                "Newer",
                now - 3_600_000,
                Some(now - 1_800_000),
            );
            add_participant(conn, older, ada, true);
            add_participant(conn, newer, ada, true);
            ids.push(older);
            ids.push(newer);
        });
        let server = ListenServer::new(path);
        let (older, newer) = (ids[0], ids[1]);
        write_items(&server, older, vec![item("ship it", Some("Ada"), ActionItemStatus::Open)]);
        write_items(&server, newer, vec![
            item("review", Some("Ada"), ActionItemStatus::Open),
            item("already done", Some("Ada"), ActionItemStatus::Done),
        ]);

        // Default status is open, newest meeting first.
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: Some(PersonRef::Name("Ada".into())),
            requester: None,
            status: None,
            since: None,
            limit: None,
        });
        let items = value["actionItems"].as_array().expect("actionItems array");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["task"], serde_json::json!("review"));
        assert_eq!(items[0]["meeting"]["title"], serde_json::json!("Newer"));
        assert_eq!(items[0]["meeting"]["id"], serde_json::json!(newer));
        assert_eq!(items[1]["task"], serde_json::json!("ship it"));
        assert_eq!(items[1]["status"], serde_json::json!("open"));

        // status=done keeps only the completed item.
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: Some(PersonRef::Name("Ada".into())),
            requester: None,
            status: Some(ActionItemStatusFilter::Done),
            since: None,
            limit: None,
        });
        let items = value["actionItems"].as_array().expect("actionItems array");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task"], serde_json::json!("already done"));

        // status=all keeps everything.
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: Some(PersonRef::Name("Ada".into())),
            requester: None,
            status: Some(ActionItemStatusFilter::All),
            since: None,
            limit: None,
        });
        assert_eq!(
            value["actionItems"].as_array().expect("actionItems array").len(),
            3
        );
    }

    #[test]
    fn list_action_items_filters_by_requester_and_since_date() {
        let now = now_ms();
        let path = seeded_db("action-items-requester", |conn| {
            let ada = person_id(conn, "Ada");
            let bob = person_id(conn, "Bob");
            let old = insert_meeting(
                conn,
                "meeting",
                now - 20 * MS_PER_DAY,
                Some(now - 20 * MS_PER_DAY + 3_600_000),
            );
            let recent = insert_meeting(conn, "meeting", now - 60_000, None);
            add_participant(conn, old, ada, true);
            add_participant(conn, recent, bob, true);
        });
        let server = ListenServer::new(path);
        let mut old_item = item("old ask", Some("Bob"), ActionItemStatus::Open);
        old_item.requester = Some(PersonRef::Name("Ada".into()));
        write_items(&server, 1, vec![old_item]);
        let mut recent_item = item("recent ask", Some("Bob"), ActionItemStatus::Open);
        recent_item.requester = Some(PersonRef::Name("Ada".into()));
        write_items(&server, 2, vec![recent_item]);

        // requester filter returns both, newest first.
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: None,
            requester: Some(PersonRef::Name("Ada".into())),
            status: None,
            since: None,
            limit: None,
        });
        assert_eq!(
            value["actionItems"].as_array().expect("actionItems array").len(),
            2
        );

        // since drops the meeting older than a week.
        let since = chrono_date_string(now - 7 * MS_PER_DAY);
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: None,
            requester: Some(PersonRef::Name("Ada".into())),
            status: None,
            since: Some(since),
            limit: None,
        });
        let items = value["actionItems"].as_array().expect("actionItems array");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task"], serde_json::json!("recent ask"));
    }

    #[test]
    fn list_action_items_matches_a_cluster_named_after_the_write() {
        let now = now_ms();
        let path = seeded_db("action-items-cluster", |conn| {
            person_id(conn, "Ada");
            let meeting = insert_meeting(conn, "meeting", now - 3_600_000, Some(now - 1_800_000));
            conn.execute(
                "INSERT INTO meeting_speakers (meeting_id, cluster_key, side, display_index) \
                 VALUES (?1, 'c1', 'near', 1)",
                rusqlite::params![meeting],
            )
            .expect("insert cluster");
        });
        let server = ListenServer::new(path.clone());
        // The AI writes the item against a still-unnamed speaker cluster.
        write_items(
            &server,
            1,
            vec![item("do the thing", Some("Speaker 1"), ActionItemStatus::Open)],
        );

        // The cluster is named later, exactly as the app binds it to a person.
        let conn = Connection::open(&path).expect("reopen db");
        conn.execute(
            "UPDATE meeting_speakers \
             SET speaker_id = (SELECT id FROM people WHERE name = 'Ada') \
             WHERE meeting_id = 1 AND cluster_key = 'c1'",
            [],
        )
        .expect("name the cluster");
        drop(conn);

        // Filtering by the person now resolves the cluster through the view.
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: Some(PersonRef::Name("Ada".into())),
            requester: None,
            status: None,
            since: None,
            limit: None,
        });
        let items = value["actionItems"].as_array().expect("actionItems array");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task"], serde_json::json!("do the thing"));
        assert_eq!(items[0]["assignee"], serde_json::json!("Ada"));
    }

    #[test]
    fn list_action_items_clamps_limit_to_two_hundred() {
        let now = now_ms();
        let path = seeded_db("action-items-limit", |conn| {
            let ada = person_id(conn, "Ada");
            let meeting = insert_meeting(conn, "meeting", now - 3_600_000, Some(now - 1_800_000));
            add_participant(conn, meeting, ada, true);
        });
        let server = ListenServer::new(path);
        let items: Vec<ActionItem> = (0..201)
            .map(|i| item(&format!("task {i}"), Some("Ada"), ActionItemStatus::Open))
            .collect();
        write_items(&server, 1, items);

        // A limit above the hard cap is truncated, never an error.
        let value = action_items_json(&server, ListActionItemsRequest {
            assignee: Some(PersonRef::Name("Ada".into())),
            requester: None,
            status: None,
            since: None,
            limit: Some(5000),
        });
        assert_eq!(
            value["actionItems"].as_array().expect("actionItems array").len(),
            200
        );
    }

    #[test]
    fn list_action_items_reports_unresolvable_and_ambiguous_people() {
        let path = seeded_db("action-items-resolve", |conn| {
            person_id(conn, "Ada");
            person_id(conn, "Bob");
            let cara = person_id(conn, "Cara");
            // "Bob" now names two people: the display name above and this
            // name variant of Cara.
            add_identifier(conn, cara, "name", "Bob");
        });
        let server = ListenServer::new(path);

        let ambiguous = server
            .list_action_items(Parameters(ListActionItemsRequest {
                assignee: Some(PersonRef::Name("Bob".into())),
                requester: None,
                status: None,
                since: None,
                limit: None,
            }))
            .expect_err("an ambiguous assignee must be an error");
        assert!(format!("{ambiguous:?}").contains("matches several people"));

        let unknown = server
            .list_action_items(Parameters(ListActionItemsRequest {
                assignee: Some(PersonRef::Name("Nobody".into())),
                requester: None,
                status: None,
                since: None,
                limit: None,
            }))
            .expect_err("an unknown assignee must be an error");
        assert!(format!("{unknown:?}").contains("no person matches"));
    }

    #[test]
    fn get_person_returns_identifiers_companies_and_caps_every_list() {
        let now = now_ms();
        let path = seeded_db("person-overview", |conn| {
            let ada = person_id(conn, "Ada");
            add_identifier(conn, ada, "email", "ada@acme.example");
            add_identifier(conn, ada, "email", "ada@gmail.com");
            add_identifier(conn, ada, "phone", "13800000000");
            add_identifier(conn, ada, "wechat", "ada_wx");
            add_company(conn, "acme.example", "Acme, Inc.", Some("key account"));
            let alice = person_id(conn, "Alice");
            add_identifier(conn, alice, "email", "alice@gmail.com");

            let mut meetings = Vec::new();
            for i in 0..6 {
                let started = now - i as i64 * 3_600_000;
                let meeting = insert_meeting(conn, "meeting", started, Some(started - 60_000));
                add_participant(conn, meeting, ada, true);
                meetings.push(meeting);
            }
            for (i, meeting) in meetings.iter().enumerate() {
                let mate = person_id(conn, &format!("Mate {i}"));
                add_participant(conn, *meeting, mate, false);
            }
        });
        let server = ListenServer::new(path);

        let value = person_json(&server, PersonRef::Name("Ada".into()));
        assert_eq!(value["personId"], serde_json::json!(1));
        assert_eq!(value["name"], serde_json::json!("Ada"));
        assert_eq!(value["kind"], serde_json::json!("person"));
        assert_eq!(value["isSelf"], serde_json::json!(false));
        // Only the non-public email domain is a company, reported with its
        // stored display name and domain.
        assert_eq!(
            value["companies"],
            serde_json::json!([{ "name": "Acme, Inc.", "domain": "acme.example" }]),
        );
        // Every list has a cap.
        assert_eq!(
            value["recentMeetings"].as_array().expect("meetings").len(),
            5
        );
        assert_eq!(
            value["coAttendees"].as_array().expect("co-attendees").len(),
            5
        );
        assert_eq!(
            value["openActionItems"].as_array().expect("items").len(),
            0
        );

        // Identifiers are name/email only; phone, WeChat and their values must
        // never leave the app over MCP.
        let kinds: Vec<&str> = value["identifiers"]
            .as_array()
            .expect("identifiers")
            .iter()
            .map(|entry| entry["kind"].as_str().expect("kind"))
            .collect();
        assert!(kinds.iter().all(|kind| *kind == "name" || *kind == "email"));
        assert!(kinds.contains(&"email"));
        let raw = value.to_string();
        assert!(raw.contains("ada@acme.example"));
        assert!(!raw.contains("13800000000"));
        assert!(!raw.contains("ada_wx"));
        assert!(!raw.contains("phone"));
        assert!(!raw.contains("wechat"));

        // A person with only a public email has no company.
        let alice_value = person_json(&server, PersonRef::Name("Alice".into()));
        assert_eq!(alice_value["companies"], serde_json::json!([]));
    }

    #[test]
    fn search_people_returns_candidates_with_id_and_context() {
        let path = seeded_db("search-people", |conn| {
            let kevin_work = person_id(conn, "Kevin");
            add_identifier(conn, kevin_work, "email", "kevin@acme.example");
            add_company(conn, "acme.example", "Acme", None);
            // A second, distinct person sharing the display name.
            let kevin_home = person_id(conn, "Kevin");
            add_identifier(conn, kevin_home, "email", "kevin.personal@gmail.com");
            // A third person should not match "kevin".
            person_id(conn, "Zoe");
        });
        let server = ListenServer::new(path);

        let value = content_json(
            server
                .search_people(Parameters(SearchPeopleRequest {
                    query: "kevin".into(),
                    limit: None,
                }))
                .expect("search_people should succeed"),
        );
        let results = value["results"].as_array().expect("results array");
        assert_eq!(results.len(), 2);
        // Both candidates carry their own id, name, email and company context
        // so an agent can pick the right one instead of guessing by name.
        let ids: Vec<i64> = results
            .iter()
            .map(|r| r["personId"].as_i64().expect("personId"))
            .collect();
        assert_eq!(ids, vec![1, 2]);
        for r in results {
            assert_eq!(r["name"], serde_json::json!("Kevin"));
            assert!(r["emails"].as_array().unwrap().len() >= 1);
        }
        let first = &results[0];
        assert_eq!(first["emails"], serde_json::json!(["kevin@acme.example"]));
        assert_eq!(first["companies"], serde_json::json!(["acme.example"]));
    }

    #[test]
    fn get_person_by_id_returns_the_exact_person() {
        let path = seeded_db("person-by-id", |conn| {
            let ada = person_id(conn, "Ada");
            add_identifier(conn, ada, "email", "ada@acme.example");
            person_id(conn, "Bob");
        });
        let server = ListenServer::new(path);

        // A numeric id is taken as-is: it must resolve to that exact row even
        // though another person exists.
        let value = person_json(&server, PersonRef::Id(1));
        assert_eq!(value["personId"], serde_json::json!(1));
        assert_eq!(value["name"], serde_json::json!("Ada"));
    }

    #[test]
    fn get_person_by_id_rejects_a_stale_id() {
        let path = seeded_db("person-stale-id", |conn| {
            person_id(conn, "Ada");
        });
        let server = ListenServer::new(path);

        // A numeric id that no longer exists is an explicit error; the server
        // never falls back to a name or to another row (design: ids are local
        // and must be re-selected after a reset).
        let err = server
            .get_person(Parameters(PersonOverviewRequest {
                person: PersonRef::Id(999),
            }))
            .expect_err("a missing id must fail");
        assert!(format!("{err}").contains("person 999 not found"), "{err}");
    }

    #[test]
    fn a_reset_database_reuses_a_numeric_id_for_a_different_person() {
        // Two fresh databases each get their own person at id=1. The same
        // number resolves to whichever person lives in that database; ids are
        // local, never portable across databases (clean-upgrade guidance:
        // discard cached ids and search again).
        let first = seeded_db("id-reuse-a", |conn| {
            person_id(conn, "Ada");
        });
        let second = seeded_db("id-reuse-b", |conn| {
            person_id(conn, "Zoe");
        });

        let first_value = person_json(&ListenServer::new(first), PersonRef::Id(1));
        assert_eq!(first_value["personId"], serde_json::json!(1));
        assert_eq!(first_value["name"], serde_json::json!("Ada"));

        let second_value = person_json(&ListenServer::new(second), PersonRef::Id(1));
        assert_eq!(second_value["personId"], serde_json::json!(1));
        assert_eq!(second_value["name"], serde_json::json!("Zoe"));
    }

    #[test]
    fn schema_mirrors_the_companies_table() {
        let path = temp_db_path("schema-companies");
        let conn = Connection::open(&path).expect("create temp db");
        conn.execute_batch(SCHEMA_SQL).expect("apply schema");

        // The table exists with the columns handy_core's baseline declares.
        let mut stmt = conn.prepare("PRAGMA table_info(companies)").expect("table_info");
        let columns: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect");
        assert_eq!(
            columns,
            ["id", "domain", "name", "notes", "created_at", "updated_at"]
        );

        // `domain` is UNIQUE COLLATE NOCASE, so the same domain in a different
        // case cannot become a second company.
        conn.execute(
            "INSERT INTO companies (domain, name, created_at, updated_at) \
             VALUES ('acme.example', 'Acme', 0, 0)",
            [],
        )
        .expect("insert company");
        assert!(
            conn.execute(
                "INSERT INTO companies (domain, name, created_at, updated_at) \
                 VALUES ('ACME.EXAMPLE', 'Acme', 0, 0)",
                [],
            )
            .is_err(),
            "domain must be unique case-insensitively",
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn get_company_returns_people_meetings_and_open_items() {
        let now = now_ms();
        let mut meeting_id = 0;
        let path = seeded_db("company-overview", |conn| {
            add_company(conn, "acme.example", "Acme, Inc.", Some("key account"));
            let ada = person_id(conn, "Ada");
            let ben = person_id(conn, "Ben");
            add_identifier(conn, ada, "email", "ada@acme.example");
            add_identifier(conn, ben, "email", "ben@acme.example");
            let meeting =
                insert_meeting_titled(conn, "meeting", "Kickoff", now - 3_600_000, Some(now - 1_800_000));
            add_participant(conn, meeting, ada, true);
            add_participant(conn, meeting, ben, false);
            meeting_id = meeting;
        });
        let server = ListenServer::new(path);
        write_items(&server, meeting_id, vec![
            item("send recap", Some("Ada"), ActionItemStatus::Open),
            item("old thing", Some("Ada"), ActionItemStatus::Done),
        ]);

        // Resolve by domain; the stored name and notes come through.
        let value = company_json(&server, "acme.example");
        assert_eq!(value["domain"], serde_json::json!("acme.example"));
        assert_eq!(value["name"], serde_json::json!("Acme, Inc."));
        assert_eq!(value["notes"], serde_json::json!("key account"));
        // People derived from the domain, name order.
        assert_eq!(
            value["people"],
            serde_json::json!([
                { "personId": 1, "name": "Ada" },
                { "personId": 2, "name": "Ben" },
            ]),
        );
        assert_eq!(value["meetings"].as_array().expect("meetings").len(), 1);
        assert_eq!(value["meetings"][0]["title"], serde_json::json!("Kickoff"));
        // Only the open item is reported.
        let items = value["openActionItems"].as_array().expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task"], serde_json::json!("send recap"));

        // A company is also addressable by its display name.
        let by_name = company_json(&server, "acme, inc.");
        assert_eq!(by_name["domain"], serde_json::json!("acme.example"));
    }

    #[test]
    fn get_company_rejects_an_unknown_value() {
        let path = seeded_db("company-unknown", |_conn| {});
        let server = ListenServer::new(path);
        let err = server
            .get_company(Parameters(CompanyOverviewRequest {
                company: "nowhere.example".into(),
            }))
            .expect_err("an unknown company must be an error");
        assert!(format!("{err:?}").contains("no company matches"));
    }

    #[test]
    fn list_meetings_filters_paginates_and_flags_summaries() {
        let now = now_ms();
        let path = seeded_db("list-filters", |conn| {
            let older = insert_meeting_titled(conn, "meeting", "Older", now - 7_200_000, Some(now - 3_600_000));
            let newer = insert_meeting_titled(conn, "meeting", "Newer", now - 3_600_000, Some(now - 1_800_000));
            let live = insert_meeting_titled(conn, "meeting", "Live", now - 600_000, None);
            insert_meeting_titled(conn, "dictation", "Dictated", now - 300_000, Some(now - 240_000));
            insert_segment(conn, older, now - 7_000_000, now - 6_900_000, "a", None, None);
            insert_segment(conn, newer, now - 3_500_000, now - 3_400_000, "b", None, None);
            set_meeting_text(conn, "enhanced_summary", newer, Some(r#"[{"title":"T","content":"C"}]"#));
            set_meeting_text(conn, "enhanced_summary", live, Some("[]"));
        });
        let server = ListenServer::new(path);

        // Default: dictations excluded, newest first, summary flags correct.
        let value = list_json(&server, ListMeetingsRequest {
            start_date: None, end_date: None, status: None, mode: None,
            folder_id: None, person: None, limit: None, offset: None,
        });
        let meetings = value["meetings"].as_array().expect("meetings array");
        assert_eq!(meetings.len(), 3);
        assert_eq!(meetings[0]["title"], serde_json::json!("Live"));
        assert_eq!(meetings[1]["title"], serde_json::json!("Newer"));
        assert_eq!(meetings[2]["title"], serde_json::json!("Older"));
        assert_eq!(meetings[0]["hasSummary"], serde_json::json!(false)); // empty array
        assert_eq!(meetings[1]["hasSummary"], serde_json::json!(true));
        assert_eq!(meetings[1]["segmentCount"], serde_json::json!(1));
        assert_eq!(meetings[1]["endedAt"], serde_json::json!(now - 1_800_000));

        // status=completed drops the live meeting.
        let value = list_json(&server, ListMeetingsRequest {
            start_date: None, end_date: None,
            status: Some(MeetingStatusFilter::Completed), mode: None,
            folder_id: None, person: None, limit: None, offset: None,
        });
        let meetings = value["meetings"].as_array().expect("meetings array");
        assert_eq!(meetings.len(), 2);

        // limit/offset pagination.
        let value = list_json(&server, ListMeetingsRequest {
            start_date: None, end_date: None, status: None, mode: None,
            folder_id: None, person: None, limit: Some(1), offset: Some(1),
        });
        let meetings = value["meetings"].as_array().expect("meetings array");
        assert_eq!(meetings.len(), 1);
        assert_eq!(meetings[0]["title"], serde_json::json!("Newer"));

        // mode='dictation' opt-in.
        let value = list_json(&server, ListMeetingsRequest {
            start_date: None, end_date: None, status: None,
            mode: Some("dictation".into()),
            folder_id: None, person: None, limit: None, offset: None,
        });
        let meetings = value["meetings"].as_array().expect("meetings array");
        assert_eq!(meetings.len(), 1);
        assert_eq!(meetings[0]["mode"], serde_json::json!("dictation"));

        // start_date filter keeps only meetings on that UTC day or later.
        let filter_day = now - 5_400_000;
        let date_str = chrono_date_string(filter_day);
        let cutoff = parse_date_to_ms(&date_str).expect("self-produced date parses");
        let value = list_json(&server, ListMeetingsRequest {
            start_date: Some(date_str),
            end_date: None, status: None, mode: None,
            folder_id: None, person: None, limit: None, offset: None,
        });
        let meetings = value["meetings"].as_array().expect("meetings array");
        let started = [now - 7_200_000, now - 3_600_000, now - 600_000];
        let expected = started.iter().filter(|t| **t >= cutoff).count();
        assert_eq!(meetings.len(), expected);
    }

    #[test]
    fn list_meetings_rejects_malformed_dates() {
        let path = seeded_db("list-bad-date", |_| {});
        let server = ListenServer::new(path);

        let err = server
            .list_meetings(Parameters(ListMeetingsRequest {
                start_date: Some("07/2026".into()),
                end_date: None, status: None, mode: None,
                folder_id: None, person: None, limit: None, offset: None,
            }))
            .expect_err("malformed date must fail");
        assert!(format!("{err}").contains("invalid date"));
    }

    #[test]
    fn list_meetings_filters_by_person_including_silent_attendees() {
        let now = now_ms();
        let path = seeded_db("list-person", |conn| {
            let alice = person_id(conn, "Alice");
            let bob = person_id(conn, "Bob");
            conn.execute(
                "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen) \
                 VALUES (?1, 'email', 'alice@corp.com', 'manual', 1)",
                [alice],
            )
            .unwrap();

            // Alice spoke; Bob was only ever in the room, silently.
            let both = insert_meeting_titled(conn, "meeting", "Both", now - 3_600_000, Some(now - 1_800_000));
            for (person, spoke) in [(alice, 1), (bob, 0)] {
                conn.execute(
                    "INSERT INTO meeting_participants (meeting_id, person_id, spoke, source) \
                     VALUES (?1, ?2, ?3, 'roster')",
                    rusqlite::params![both, person, spoke],
                )
                .unwrap();
            }
            // Alice alone, and no speech at all: still her meeting.
            let silent = insert_meeting_titled(conn, "meeting", "Silent", now - 2_000_000, Some(now - 1_000_000));
            conn.execute(
                "INSERT INTO meeting_participants (meeting_id, person_id, spoke, source) \
                 VALUES (?1, ?2, 0, 'roster')",
                rusqlite::params![silent, alice],
            )
            .unwrap();
            // Bob alone, so Alice must not see it.
            let bob_only = insert_meeting_titled(conn, "meeting", "Bob only", now - 900_000, Some(now - 600_000));
            conn.execute(
                "INSERT INTO meeting_participants (meeting_id, person_id, spoke, source) \
                 VALUES (?1, ?2, 1, 'roster')",
                rusqlite::params![bob_only, bob],
            )
            .unwrap();
        });
        let server = ListenServer::new(path);

        let titles = |person: PersonRef| {
            let value = list_json(&server, ListMeetingsRequest {
                start_date: None, end_date: None, status: None, mode: None,
                folder_id: None, person: Some(person), limit: None, offset: None,
            });
            value["meetings"].as_array().expect("meetings array").iter()
                .map(|m| m["title"].as_str().expect("title").to_owned()).collect::<Vec<_>>()
        };

        // Newest first, and the all-silent meeting is included (spec scenario).
        assert_eq!(titles(PersonRef::Name("alice".into())), ["Silent", "Both"]);
        // The same person resolves through an email identifier, case-insensitively.
        assert_eq!(titles(PersonRef::Name("ALICE@corp.com".into())), ["Silent", "Both"]);
        // A numeric id is used as-is (Bob is in both his own meeting and "Both").
        assert_eq!(titles(PersonRef::Id(2)), ["Bob only", "Both"]);
    }

    #[test]
    fn list_meetings_person_resolution_errors_name_the_candidates() {
        let path = seeded_db("list-person-errors", |conn| {
            // "Al" is both a person's current name and an old name kept as an
            // identifier of someone else, so a lookup is ambiguous.
            person_id(conn, "Al");
            let alice = person_id(conn, "Alice");
            conn.execute(
                "INSERT INTO person_identifiers (person_id, kind, value, source, first_seen) \
                 VALUES (?1, 'name', 'Al', 'manual', 1)",
                [alice],
            )
            .unwrap();
        });
        let server = ListenServer::new(path);

        let err = server
            .list_meetings(Parameters(ListMeetingsRequest {
                start_date: None, end_date: None, status: None, mode: None,
                folder_id: None, person: Some(PersonRef::Name("Al".into())), limit: None, offset: None,
            }))
            .expect_err("ambiguous person must fail");
        let message = format!("{err}");
        assert!(message.contains("several people"), "{message}");
        assert!(message.contains("Al (#1)") && message.contains("Alice (#2)"), "{message}");

        let err = server
            .list_meetings(Parameters(ListMeetingsRequest {
                start_date: None, end_date: None, status: None, mode: None,
                folder_id: None, person: Some(PersonRef::Name("Nobody".into())), limit: None, offset: None,
            }))
            .expect_err("unknown person must fail");
        assert!(format!("{err}").contains("no person matches"), "{err}");
    }

    #[test]
    fn search_transcripts_uses_fts_and_wall_clock_times() {
        let now = now_ms();
        let path = seeded_db("search-transcripts", |conn| {
            let hit = insert_meeting_titled(conn, "meeting", "Budget", now - 3_600_000, Some(now - 1_800_000));
            insert_segment(
                conn,
                hit,
                now - 3_500_000,
                now - 3_490_000,
                "the quarterly revenue forecast looks strong",
                Some("Alice"),
                None,
            );
            // A dictation with the same word must never surface.
            let dictation = insert_meeting_titled(conn, "dictation", "Dictated", now - 600_000, Some(now - 540_000));
            insert_segment(conn, dictation, now - 590_000, now - 580_000, "revenue", None, None);
            // A meeting without the term stays out of the results.
            let quiet = insert_meeting_titled(conn, "meeting", "Quiet", now - 1_800_000, Some(now - 900_000));
            insert_segment(conn, quiet, now - 1_700_000, now - 1_690_000, "nothing here", None, None);
        });
        let server = ListenServer::new(path);

        let value = search_json(&server, SearchMeetingsRequest {
            query: "revenue".into(),
            scope: None,
            limit: None,
        });
        let results = value["results"].as_array().expect("results array");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["meetingId"], serde_json::json!(1));
        assert_eq!(results[0]["title"], serde_json::json!("Budget"));
        let snippet = results[0]["snippet"].as_str().expect("snippet string");
        assert!(snippet.contains("[revenue]"), "snippet marks the hit: {snippet}");
        assert_eq!(results[0]["startMs"], serde_json::json!(now - 3_500_000));

        // Multiple words AND together: a non-matching second term yields 0.
        let value = search_json(&server, SearchMeetingsRequest {
            query: "revenue missingword".into(),
            scope: Some(SearchScope::Transcripts),
            limit: None,
        });
        let results = value["results"].as_array().expect("results array");
        assert_eq!(results.len(), 0);

        // FTS syntax in user input never escapes: a stray quote is treated as
        // a literal term (tokenized to `looks`) instead of a syntax error.
        let value = search_json(&server, SearchMeetingsRequest {
            query: "revenue \"looks".into(),
            scope: Some(SearchScope::Transcripts),
            limit: None,
        });
        let results = value["results"].as_array().expect("results array");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["meetingId"], serde_json::json!(1));

        // Empty/whitespace query: no FTS syntax error, just no results.
        let value = search_json(&server, SearchMeetingsRequest {
            query: "   ".into(),
            scope: None,
            limit: None,
        });
        assert_eq!(value["results"].as_array().expect("results array").len(), 0);
    }

    #[test]
    fn search_scratchpad_and_summary_return_excerpts() {
        let now = now_ms();
        let path = seeded_db("search-columns", |conn| {
            let id = insert_meeting_titled(conn, "meeting", "Sync", now - 3_600_000, Some(now - 1_800_000));
            set_meeting_text(
                conn,
                "user_scratchpad",
                id,
                Some("follow up with Alice about the budget review next week"),
            );
            set_meeting_text(
                conn,
                "enhanced_summary",
                id,
                Some(r#"[{"title":"Decisions","content":"Team approved the roadmap"}]"#),
            );
            // Dictation rows are excluded from every scope.
            let dictation = insert_meeting_titled(conn, "dictation", "Dictated", now - 600_000, Some(now - 540_000));
            set_meeting_text(conn, "user_scratchpad", dictation, Some("budget notes"));
        });
        let server = ListenServer::new(path);

        let value = search_json(&server, SearchMeetingsRequest {
            query: "budget".into(),
            scope: Some(SearchScope::Scratchpad),
            limit: None,
        });
        let results = value["results"].as_array().expect("results array");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["meetingId"], serde_json::json!(1));
        let excerpt_text = results[0]["excerpt"].as_str().expect("excerpt string");
        assert!(excerpt_text.contains("budget"), "excerpt contains hit: {excerpt_text}");

        let value = search_json(&server, SearchMeetingsRequest {
            query: "roadmap".into(),
            scope: Some(SearchScope::Summary),
            limit: None,
        });
        let results = value["results"].as_array().expect("results array");
        assert_eq!(results.len(), 1);
        assert!(results[0]["excerpt"].as_str().expect("excerpt").contains("roadmap"));

        // A summary scope query that only exists in scratchpad finds nothing.
        let value = search_json(&server, SearchMeetingsRequest {
            query: "follow up".into(),
            scope: Some(SearchScope::Summary),
            limit: None,
        });
        assert_eq!(value["results"].as_array().expect("results").len(), 0);
    }

    #[test]
    fn overview_returns_metadata_without_raw_transcript() {
        let now = now_ms();
        let path = seeded_db("overview", |conn| {
            let id = insert_meeting_titled(conn, "meeting", "Review", now - 3_600_000, Some(now - 1_800_000));
            let alice = person_id(conn, "Alice");
            insert_segment(conn, id, now - 3_500_000, now - 3_490_000, "secret words", Some("Alice"), None);
            insert_segment(conn, id, now - 3_400_000, now - 3_390_000, "more", None, Some(alice));
            insert_segment(conn, id, now - 3_300_000, now - 3_290_000, "unlabeled", None, None);
            // Participation drives `attendees`: Alice spoke, the room account
            // stayed silent but is still present, and it is a shared account.
            let room = person_id(conn, "Meeting Room");
            conn.execute("UPDATE people SET kind = 'shared' WHERE id = ?1", [room]).unwrap();
            for (person, spoke) in [(alice, 1), (room, 0)] {
                conn.execute(
                    "INSERT INTO meeting_participants (meeting_id, person_id, spoke, source) \
                     VALUES (?1, ?2, ?3, 'roster')",
                    rusqlite::params![id, person, spoke],
                )
                .unwrap();
            }
            set_meeting_text(conn, "user_scratchpad", id, Some("my own notes"));
            set_meeting_text(
                conn,
                "enhanced_summary",
                id,
                Some(r#"[{"title":"Key Points","content":"Discussed budget"}]"#),
            );
            // Tasks live in their own table now; the assignee points at Alice.
            conn.execute(
                "INSERT INTO tasks (meeting_id, item_key, text, assignee_id, status, position) \
                 VALUES (?1, ?2, 'Send recap', ?3, 'open', 0)",
                rusqlite::params![id, "send recap\u{1f}Alice", alice],
            )
            .unwrap();
        });
        let server = ListenServer::new(path);

        let value = overview_json(&server, 1);

        assert_eq!(value["title"], serde_json::json!("Review"));
        assert_eq!(value["startedAt"], serde_json::json!(now - 3_600_000));
        assert_eq!(value["endedAt"], serde_json::json!(now - 1_800_000));
        // Attendees come from the participation table with identity: who they
        // are, whether they spoke, and whether they are a shared account.
        assert_eq!(
            value["attendees"],
            serde_json::json!([
                {"personId": 1, "name": "Alice", "spoke": true, "kind": "person"},
                {"personId": 2, "name": "Meeting Room", "spoke": false, "kind": "shared"},
            ])
        );
        assert_eq!(value["userScratchpad"], serde_json::json!("my own notes"));
        let summary = value["enhancedSummary"].as_array().expect("summary sections");
        assert_eq!(summary[0]["title"], serde_json::json!("Key Points"));
        assert_eq!(summary[0]["content"], serde_json::json!("Discussed budget"));
        let items = value["actionItems"].as_array().expect("action items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task"], serde_json::json!("Send recap"));
        assert_eq!(items[0]["assignee"], serde_json::json!("Alice"));
        assert_eq!(items[0]["assigneeId"], serde_json::json!(1));
        assert_eq!(items[0]["status"], serde_json::json!("open"));
        assert!(items[0]["requester"].is_null());
        assert!(items[0]["requesterId"].is_null());
        assert!(items[0]["dueAt"].is_null());
        assert_eq!(value["segmentCount"], serde_json::json!(3));

        // The raw transcript must never leak through the overview.
        let obj = value.as_object().expect("overview object");
        assert!(!obj.contains_key("segments"));
        let dumped = serde_json::to_string(&value).expect("serialize overview");
        assert!(!dumped.contains("secret words"));
    }

    #[test]
    fn overview_unknown_id_and_corrupted_json_are_handled() {
        let path = seeded_db("overview-edges", |conn| {
            let id = insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            set_meeting_text(conn, "enhanced_summary", id, Some("{not json"));
        });
        let server = ListenServer::new(path);

        let err = server
            .get_meeting_overview(Parameters(OverviewRequest { meeting_id: 999 }))
            .expect_err("unknown id must fail");
        assert!(format!("{err}").contains("meeting 999 not found"));

        // Corrupted summary degrades to null instead of failing the tool.
        let value = overview_json(&server, 1);
        assert!(value["enhancedSummary"].is_null());
        assert!(value["actionItems"].is_null());
    }

    #[test]
    fn write_action_items_upsert_keeps_ids_and_drops_stale_rows() {
        let path = seeded_db("write-upsert", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
        });
        let server = ListenServer::new(path.clone());

        write_items(&server, 1, vec![
            item("Send recap", Some("Alice"), ActionItemStatus::Open),
            item("Book the room", Some("Bob"), ActionItemStatus::Open),
        ]);
        let after_first = task_rows(&path);
        assert_eq!(after_first.len(), 2);
        let recap_id = id_of_key(&after_first, "send recap");

        // Same list, one status changed: every id stays put.
        write_items(&server, 1, vec![
            item("Send recap", Some("Alice"), ActionItemStatus::Done),
            item("Book the room", Some("Bob"), ActionItemStatus::Open),
        ]);
        let after_second = task_rows(&path);
        assert_eq!(after_second.len(), 2);
        assert_eq!(id_of_key(&after_second, "send recap"), recap_id);

        // Drop one and add one: the surviving item keeps its id.
        write_items(&server, 1, vec![
            item("Send recap", Some("Alice"), ActionItemStatus::Done),
            item("Send the deck", Some("Bob"), ActionItemStatus::Open),
        ]);
        let after_third = task_rows(&path);
        assert_eq!(after_third.len(), 2);
        assert_eq!(id_of_key(&after_third, "send recap"), recap_id);
        assert!(after_third.iter().any(|(_, key)| key.starts_with("send the deck")));
        assert!(!after_third.iter().any(|(_, key)| key.starts_with("book the room")));

        // The stored status of the kept item reflects the latest write.
        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        let recap = items.iter().find(|i| i["task"] == serde_json::json!("Send recap")).expect("recap");
        assert_eq!(recap["status"], serde_json::json!("done"));
    }

    #[test]
    fn write_action_items_empty_array_clears_the_meeting() {
        let path = seeded_db("write-clear", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
        });
        let server = ListenServer::new(path.clone());

        write_items(&server, 1, vec![item("Send recap", Some("Alice"), ActionItemStatus::Open)]);
        assert_eq!(task_rows(&path).len(), 1);

        let result = write_items(&server, 1, Vec::new());
        assert_eq!(result["actionItemsWritten"], serde_json::json!(false));
        assert_eq!(result["items"], serde_json::json!(0));
        assert!(task_rows(&path).is_empty());
        assert!(overview_json(&server, 1)["actionItems"].is_null());
    }

    #[test]
    fn write_action_items_split_multiple_assignees_into_rows() {
        let path = seeded_db("write-assignees", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            person_id(conn, "Alice");
            person_id(conn, "Bob");
        });
        let server = ListenServer::new(path.clone());

        let result = write_items(&server, 1, vec![ActionItem {
            task: "Review the plan".into(),
            assignee: None,
            assignees: Some(vec![
                PersonRef::Name("Alice".into()),
                PersonRef::Name("Bob".into()),
            ]),
            requester: None,
            due: None,
            status: ActionItemStatus::Open,
        }]);
        assert_eq!(result["items"], serde_json::json!(2));

        // One row per assignee, same text, ordered as sent.
        let rows = task_rows(&path);
        assert_eq!(rows.len(), 2);
        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        let names: Vec<_> = items.iter().map(|i| i["assignee"].as_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["Alice", "Bob"]);
        assert!(items.iter().all(|i| i["task"] == serde_json::json!("Review the plan")));
    }

    #[test]
    fn write_action_items_follow_a_speaker_cluster_and_keep_unknown_text() {
        let path = seeded_db("write-speaker", |conn| {
            let meeting = insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            // Speaker 2 exists as an unnamed cluster; there is no Speaker 9.
            conn.execute(
                "INSERT INTO meeting_speakers (meeting_id, cluster_key, side, display_index) \
                 VALUES (?1, 's0', 'far', 2)",
                [meeting],
            )
            .expect("insert cluster");
        });
        let server = ListenServer::new(path.clone());

        write_items(&server, 1, vec![
            item("Follow up", Some("Speaker 2"), ActionItemStatus::Open),
            item("Ping later", Some("Speaker 9"), ActionItemStatus::Open),
        ]);

        // The known index shows the cluster's current label; the unknown index
        // (and any other free text) keeps its raw text.
        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        assert_eq!(items[0]["assignee"], serde_json::json!("Speaker 2"));
        assert!(items[0]["assigneeId"].is_null());
        assert_eq!(items[1]["assignee"], serde_json::json!("Speaker 9"));
        assert!(items[1]["assigneeId"].is_null());

        // Naming the cluster renames the task's assignee without a rewrite.
        let conn = Connection::open(&path).expect("reopen temp db");
        let ada = person_id(&conn, "Ada");
        conn.execute(
            "UPDATE meeting_speakers SET speaker_id = ?1 WHERE cluster_key = 's0'",
            [ada],
        )
        .expect("bind cluster");
        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        assert_eq!(items[0]["assignee"], serde_json::json!("Ada"));
        assert_eq!(items[0]["assigneeId"], serde_json::json!(ada));
        assert_eq!(items[1]["assignee"], serde_json::json!("Speaker 9"));
    }

    #[test]
    fn write_action_items_record_requester_and_due_date() {
        let path = seeded_db("write-requester", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            person_id(conn, "Alice"); // requester
            person_id(conn, "Bob"); // assignee
        });
        let server = ListenServer::new(path);

        write_items(&server, 1, vec![ActionItem {
            task: "Prepare the report".into(),
            assignee: Some(PersonRef::Name("bob".into())), // case-insensitive person match
            assignees: None,
            requester: Some(PersonRef::Name("Alice".into())),
            due: Some("2026-03-01".into()),
            status: ActionItemStatus::Open,
        }]);

        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        assert_eq!(items[0]["task"], serde_json::json!("Prepare the report"));
        assert_eq!(items[0]["assignee"], serde_json::json!("Bob"));
        assert_eq!(items[0]["assigneeId"], serde_json::json!(2));
        assert_eq!(items[0]["requester"], serde_json::json!("Alice"));
        assert_eq!(items[0]["requesterId"], serde_json::json!(1));
        assert_eq!(
            items[0]["dueAt"],
            serde_json::json!(parse_date_to_ms("2026-03-01").expect("valid date"))
        );
    }

    #[test]
    fn write_action_items_reject_bad_due_and_keep_the_row_list_unchanged() {
        let path = seeded_db("write-bad-due", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
        });
        let server = ListenServer::new(path.clone());

        write_items(&server, 1, vec![item("Send recap", Some("Alice"), ActionItemStatus::Open)]);
        let before = task_rows(&path);

        // A malformed due date fails before anything is written.
        let err = server
            .write_meeting_action_items(Parameters(WriteActionItemsRequest {
                meeting_id: 1,
                items: vec![ActionItem {
                    task: "Book the room".into(),
                    assignee: Some(PersonRef::Name("Bob".into())),
                    assignees: None,
                    requester: None,
                    due: Some("03/2026".into()),
                    status: ActionItemStatus::Open,
                }],
            }))
            .expect_err("bad due date must fail");
        assert!(format!("{err}").contains("invalid date"), "{err}");
        assert_eq!(task_rows(&path), before);
    }

    #[test]
    fn write_action_items_bump_the_meeting_revision_once_per_batch() {
        // -- Task 4.4: a batch write joins the sync queue exactly once, no
        // matter how many rows it lands.
        let path = seeded_db("write-revision-batch", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
        });
        let server = ListenServer::new(path.clone());
        // The migration stamps fresh meetings at revision 1, dirty.
        assert_eq!(meeting_revision(&path, 1), (1, 1, 0));

        write_items(
            &server,
            1,
            vec![
                item("Send recap", Some("Ada"), ActionItemStatus::Open),
                item("Book the room", Some("Bob"), ActionItemStatus::Open),
                item("Draft agenda", None, ActionItemStatus::Open),
            ],
        );

        let (version, dirty, updated_at) = meeting_revision(&path, 1);
        assert_eq!(version, 2);
        assert_eq!(dirty, 1);
        assert!(updated_at > 0);
    }

    #[test]
    fn rewriting_the_same_action_items_keeps_the_revision_untouched() {
        // -- Task 4.4: an agent replaying its last write must not bump the
        // revision or refresh the timestamp (spec: same content, no change).
        let path = seeded_db("write-revision-replay", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            insert_meeting(conn, "meeting", now_ms() - 30_000, None);
        });
        let server = ListenServer::new(path.clone());
        write_items(
            &server,
            1,
            vec![
                item("Send recap", Some("Ada"), ActionItemStatus::Open),
                item("Book the room", Some("Bob"), ActionItemStatus::Open),
            ],
        );
        let before = meeting_revision(&path, 1);
        let rows_before = task_rows(&path);

        // The identical list again: no write touches the database.
        write_items(
            &server,
            1,
            vec![
                item("Send recap", Some("Ada"), ActionItemStatus::Open),
                item("Book the room", Some("Bob"), ActionItemStatus::Open),
            ],
        );
        assert_eq!(meeting_revision(&path, 1), before);
        assert_eq!(task_rows(&path), rows_before);

        // An empty list against a meeting without tasks is also a no-op.
        write_items(&server, 2, vec![]);
        assert_eq!(meeting_revision(&path, 2), (1, 1, 0));

        // One flipped status does count as a change and bumps the revision.
        write_items(
            &server,
            1,
            vec![
                item("Send recap", Some("Ada"), ActionItemStatus::Done),
                item("Book the room", Some("Bob"), ActionItemStatus::Open),
            ],
        );
        let (version, dirty, updated_at) = meeting_revision(&path, 1);
        assert_eq!(version, before.0 + 1);
        assert_eq!(dirty, 1);
        assert!(updated_at >= before.2);
    }

    #[test]
    fn write_action_items_fail_against_a_tombstoned_meeting_without_changes() {
        // -- Task 4.4: a late write racing a delete must not resurrect the
        // meeting, touch its task rows or bump the tombstone's revision.
        let now = now_ms();
        let path = seeded_db("write-tombstone-race", |conn| {
            insert_meeting(conn, "meeting", now - 60_000, None);
        });
        let server = ListenServer::new(path.clone());
        write_items(&server, 1, vec![item("Send recap", Some("Ada"), ActionItemStatus::Open)]);
        let revision_before = meeting_revision(&path, 1);
        let rows_before = task_rows(&path);

        // The desktop app tombstones the meeting, then the agent's write
        // lands late.
        {
            let conn = Connection::open(&path).expect("reopen temp db");
            conn.execute("UPDATE meetings SET deleted_at = ?1 WHERE id = 1", [now])
                .expect("tombstone meeting");
        }

        let err = server
            .write_meeting_action_items(Parameters(WriteActionItemsRequest {
                meeting_id: 1,
                items: vec![item("New task", None, ActionItemStatus::Open)],
            }))
            .expect_err("late write to a tombstoned meeting must fail");
        assert!(format!("{err}").contains("not found"), "{err}");
        assert_eq!(task_rows(&path), rows_before);
        assert_eq!(meeting_revision(&path, 1), revision_before);
    }

    #[test]
    fn a_failed_action_items_write_leaves_the_revision_untouched() {
        // -- Task 4.4: an item failing validation aborts the whole write, so
        // rows and sync-tracking columns stay exactly as before.
        let path = seeded_db("write-revision-rollback", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
        });
        let server = ListenServer::new(path.clone());
        write_items(&server, 1, vec![item("Send recap", Some("Ada"), ActionItemStatus::Open)]);
        let before = meeting_revision(&path, 1);

        let err = server
            .write_meeting_action_items(Parameters(WriteActionItemsRequest {
                meeting_id: 1,
                items: vec![
                    item("Book the room", Some("Bob"), ActionItemStatus::Open),
                    ActionItem {
                        task: "Bad date".into(),
                        assignee: None,
                        assignees: None,
                        requester: None,
                        due: Some("03/2026".into()),
                        status: ActionItemStatus::Open,
                    },
                ],
            }))
            .expect_err("bad due date must fail");
        assert!(format!("{err}").contains("invalid date"), "{err}");
        assert_eq!(meeting_revision(&path, 1), before);
    }

    #[test]
    fn action_item_status_rejects_values_outside_open_and_done() {
        assert!(serde_json::from_str::<ActionItemStatus>("\"open\"").is_ok());
        assert!(serde_json::from_str::<ActionItemStatus>("\"done\"").is_ok());
        assert!(serde_json::from_str::<ActionItemStatus>("\"maybe\"").is_err());
        assert!(serde_json::from_str::<ActionItemStatus>("\"OPEN\"").is_err());
    }

    #[test]
    fn write_action_items_refuse_a_database_without_the_new_tables() {
        // A database from an older kiword has no `people`/`tasks` tables.
        let path = temp_db_path("old-schema");
        let conn = Connection::open(&path).expect("create temp db");
        conn.execute_batch(
            "CREATE TABLE meetings (id INTEGER PRIMARY KEY, mode TEXT, title TEXT, \
             started_at INTEGER, ended_at INTEGER);",
        )
        .expect("old schema");
        drop(conn);
        let server = ListenServer::new(path);

        let err = server
            .write_meeting_action_items(Parameters(WriteActionItemsRequest {
                meeting_id: 1,
                items: vec![item("Send recap", None, ActionItemStatus::Open)],
            }))
            .expect_err("old schema must be rejected");
        assert!(format!("{err}").contains("no 'people' table"), "{err}");
    }

    #[test]
    fn write_action_items_accept_a_person_id_for_assignee_and_requester() {
        let path = seeded_db("task-by-id", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            person_id(conn, "Ada");
            person_id(conn, "Bob");
        });
        let server = ListenServer::new(path);

        // A numeric id selects the exact person, independent of display name.
        write_items(&server, 1, vec![ActionItem {
            task: "Ship the release".into(),
            assignee: Some(PersonRef::Id(2)),
            assignees: None,
            requester: Some(PersonRef::Id(1)),
            due: None,
            status: ActionItemStatus::Open,
        }]);

        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        assert_eq!(items[0]["assignee"], serde_json::json!("Bob"));
        assert_eq!(items[0]["assigneeId"], serde_json::json!(2));
        assert_eq!(items[0]["requester"], serde_json::json!("Ada"));
        assert_eq!(items[0]["requesterId"], serde_json::json!(1));
        // Selected ids leave no unresolved text.
        assert!(items[0]["assigneeText"].is_null());
        assert!(items[0]["requesterText"].is_null());
    }

    #[test]
    fn write_action_items_reject_an_absent_id_without_partial_writes() {
        let path = seeded_db("task-absent-id", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            person_id(conn, "Ada");
        });
        let server = ListenServer::new(path.clone());

        // One good item and one with a stale id: the whole write must fail and
        // leave no rows behind.
        let err = server
            .write_meeting_action_items(Parameters(WriteActionItemsRequest {
                meeting_id: 1,
                items: vec![
                    item("Send recap", Some("Ada"), ActionItemStatus::Open),
                    ActionItem {
                        task: "Stale task".into(),
                        assignee: Some(PersonRef::Id(999)),
                        assignees: None,
                        requester: None,
                        due: None,
                        status: ActionItemStatus::Open,
                    },
                ],
            }))
            .expect_err("a stale id must reject the write");
        assert!(format!("{err}").contains("person 999 not found"), "{err}");
        assert_eq!(task_rows(&path), vec![] as Vec<(i64, String)>);
    }

    #[test]
    fn write_action_items_keep_same_name_assignees_separate_across_reordered_writes() {
        let path = seeded_db("task-same-name", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            // Two distinct people sharing the display name "Kevin".
            person_id(conn, "Kevin");
            person_id(conn, "Kevin");
        });
        let server = ListenServer::new(path.clone());

        // First write assigns the task to both Kevins by id.
        write_items(&server, 1, vec![ActionItem {
            task: "Review the plan".into(),
            assignee: None,
            assignees: Some(vec![PersonRef::Id(1), PersonRef::Id(2)]),
            requester: None,
            due: None,
            status: ActionItemStatus::Open,
        }]);
        let first = task_rows(&path);
        assert_eq!(first.len(), 2);

        // Rewrite the same list with the ids in reverse order: each row keeps
        // its original task id because the key is the resolved person id.
        write_items(&server, 1, vec![ActionItem {
            task: "Review the plan".into(),
            assignee: None,
            assignees: Some(vec![PersonRef::Id(2), PersonRef::Id(1)]),
            requester: None,
            due: None,
            status: ActionItemStatus::Open,
        }]);
        let second = task_rows(&path);
        assert_eq!(second.len(), 2);
        let first_ids: Vec<i64> = first.iter().map(|(id, _)| *id).collect();
        let second_ids: Vec<i64> = second.iter().map(|(id, _)| *id).collect();
        assert_eq!(first_ids, second_ids);
    }

    #[test]
    fn write_action_items_persist_unresolved_requester_text() {
        let path = seeded_db("task-requester-text", |conn| {
            insert_meeting(conn, "meeting", now_ms() - 60_000, None);
            person_id(conn, "Ada");
        });
        let server = ListenServer::new(path);

        // An ambiguous/unresolved requester name is kept as text, with no id.
        write_items(&server, 1, vec![ActionItem {
            task: "Send notes".into(),
            assignee: Some(PersonRef::Name("Ada".into())),
            assignees: None,
            requester: Some(PersonRef::Name("Someone Unknown".into())),
            due: None,
            status: ActionItemStatus::Open,
        }]);

        let items = overview_json(&server, 1);
        let items = items["actionItems"].as_array().expect("action items");
        assert_eq!(items[0]["assignee"], serde_json::json!("Ada"));
        assert_eq!(items[0]["assigneeId"], serde_json::json!(1));
        assert_eq!(items[0]["requester"], serde_json::json!("Someone Unknown"));
        assert!(items[0]["requesterId"].is_null());
        assert_eq!(items[0]["requesterText"], serde_json::json!("Someone Unknown"));
    }

    #[test]
    fn transcript_segments_filter_and_use_wall_clock_times() {
        let now = now_ms();
        let start = now - 3_600_000;
        let path = seeded_db("segments-filter", |conn| {
            let id = insert_meeting_titled(conn, "meeting", "Filters", start, Some(start + 1_800_000));
            insert_segment(conn, id, start, start + 10_000, "alpha intro", Some("Alice"), None);
            insert_segment(conn, id, start + 60_000, start + 70_000, "beta budget", Some("Bob"), None);
            insert_segment(conn, id, start + 120_000, start + 130_000, "gamma wrap", Some("Alice"), None);
        });
        let server = ListenServer::new(path);

        // Unfiltered: oldest first, wall-clock ms, chapter title passthrough.
        let value = segments_json(&server, TranscriptSegmentRequest {
            meeting_id: 1, speaker_name: None, time_range: None, keyword: None,
        });
        let segments = value["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0]["speakerName"], serde_json::json!("Alice"));
        assert_eq!(segments[0]["startMs"], serde_json::json!(start));
        assert_eq!(segments[1]["startMs"], serde_json::json!(start + 60_000));
        assert_eq!(segments[1]["endMs"], serde_json::json!(start + 70_000));
        assert!(segments[0]["chapterTitle"].is_null());

        // Speaker filter.
        let value = segments_json(&server, TranscriptSegmentRequest {
            meeting_id: 1, speaker_name: Some("bob".into()), time_range: None, keyword: None,
        });
        let segments = value["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["text"], serde_json::json!("beta budget"));

        // Keyword filter (case-insensitive LIKE).
        let value = segments_json(&server, TranscriptSegmentRequest {
            meeting_id: 1, speaker_name: None, time_range: None, keyword: Some("BUDGET".into()),
        });
        let segments = value["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["speakerName"], serde_json::json!("Bob"));

        // Absolute time window with overlap semantics: start+55s..start+65s
        // catches the start+60s..start+70s segment only.
        let value = segments_json(&server, TranscriptSegmentRequest {
            meeting_id: 1, speaker_name: None,
            time_range: Some(TimeRange { start_ms: start + 55_000, end_ms: start + 65_000 }),
            keyword: None,
        });
        let segments = value["segments"].as_array().expect("segments array");
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0]["text"], serde_json::json!("beta budget"));

        // Unknown meeting is an explicit error.
        let err = server
            .get_transcript_segment(Parameters(TranscriptSegmentRequest {
                meeting_id: 42, speaker_name: None, time_range: None, keyword: None,
            }))
            .expect_err("unknown meeting must fail");
        assert!(format!("{err}").contains("meeting 42 not found"));
    }

    #[test]
    fn voice_clusters_resolve_to_names_in_every_reader() {
        let now = now_ms();
        let (done_at, live_at) = (now - 3_500_000, now - 500_000);
        let path = seeded_db("voice-clusters", |conn| {
            let done = insert_meeting_titled(conn, "meeting", "Standup", now - 3_600_000, Some(now - 1_800_000));
            let live = insert_meeting_titled(conn, "meeting", "Live", now - 600_000, None);
            let ada = person_id(conn, "Ada");
            let kevin = person_id(conn, "Kevin");
            // s0 is bound to a person, s1 is anonymous and s2 was merged into s1.
            for (meeting, key, index, person, merged_into) in [
                (done, "s0", 1, Some(ada), None),
                (done, "s1", 2, None, None),
                (done, "s2", 3, None, Some("s1")),
                (live, "s0", 1, None, None),
            ] {
                conn.execute(
                    "INSERT INTO meeting_speakers \
                     (meeting_id, cluster_key, side, display_index, speaker_id, name_source, merged_into) \
                     VALUES (?1, ?2, 'far', ?3, ?4, ?5, ?6)",
                    rusqlite::params![meeting, key, index, person, person.map(|_| "manual"), merged_into],
                )
                .expect("insert cluster");
            }
            // Rows as the app writes them: clustered rows carry the key (plus the person or the
            // "Speaker N" label); UIA-named and self rows stay unclustered.
            for (meeting, at, text, person, label, key) in [
                (done, done_at, "budget review", Some(ada), None, Some("s0")),
                (done, done_at + 10_000, "shipping plan", None, Some("Speaker 2"), Some("s1")),
                (done, done_at + 20_000, "more shipping", None, Some("Speaker 2"), Some("s1")),
                (done, done_at + 30_000, "uia named line", None, Some("Bob"), None),
                (done, done_at + 40_000, "my own line", Some(kevin), None, None),
                (live, live_at, "live words", None, Some("Speaker 1"), Some("s0")),
            ] {
                conn.execute(
                    "INSERT INTO segments \
                     (meeting_id, speaker_id, speaker_label, cluster_key, start_ms, end_ms, text, is_overlapping) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    rusqlite::params![meeting, person, label, key, at, at + 1_000, text],
                )
                .expect("insert segment");
            }
        });
        let server = ListenServer::new(path.clone());
        let segment_request = |speaker_name: Option<&str>| TranscriptSegmentRequest {
            meeting_id: 1, speaker_name: speaker_name.map(String::from), time_range: None, keyword: None,
        };

        let all = segments_json(&server, segment_request(None));
        let names: Vec<_> = all["segments"].as_array().expect("segments array").iter()
            .map(|s| s["speakerName"].as_str().expect("speaker name").to_owned()).collect();
        assert_eq!(names, ["Ada", "Speaker 2", "Speaker 2", "Bob", "Kevin"]);
        // The speaker filter matches the resolved cluster name as well.
        for (filter, expected) in [("speaker 2", 2), ("ada", 1)] {
            let value = segments_json(&server, segment_request(Some(filter)));
            assert_eq!(value["segments"].as_array().expect("segments array").len(), expected, "{filter}");
        }

        // The overview reads the participation table, not the voice clusters,
        // so this seed (which records no participants) reports none.
        assert_eq!(overview_json(&server, 1)["attendees"], serde_json::json!([]));
        let attendees = serde_json::json!(["Ada", "Bob", "Kevin", "Speaker 2"]);
        let listed = list_json(&server, ListMeetingsRequest {
            start_date: None, end_date: None, status: None, mode: None,
            folder_id: None, person: None, limit: None, offset: None,
        });
        assert_eq!(listed["meetings"][0]["attendees"], serde_json::json!(["Speaker 1"]));
        assert_eq!(listed["meetings"][1]["attendees"], attendees);

        let found = search_json(&server, SearchMeetingsRequest { query: "shipping".into(), scope: None, limit: None });
        assert_eq!(found["results"][0]["speakerName"], serde_json::json!("Speaker 2"));

        // The meeting in progress reads through the same resolved view.
        assert_eq!(transcript_json(&server, Some(10))["segments"][0]["speaker"], serde_json::json!("Speaker 1"));
        assert_eq!(
            participants_json(&server)["participants"],
            serde_json::json!([{ "name": "Speaker 1", "personId": null }]),
        );

        // Voice material never reaches the database the MCP server reads.
        let conn = Connection::open(&path).expect("reopen temp db");
        let columns: Vec<String> = conn.prepare("PRAGMA table_info(meeting_speakers)").expect("table_info")
            .query_map([], |row| row.get::<_, String>(1)).expect("columns")
            .collect::<Result<_, _>>().expect("column names");
        assert!(columns.iter().all(|c| !c.contains("embed") && !c.contains("centroid")), "{columns:?}");
    }

    /// Like `seeded_db`, but inside its own directory, so the attachment root
    /// this server derives from `db.parent()` belongs to this test alone.
    fn seeded_db_in_own_dir(tag: &str, seed: impl FnOnce(&Connection)) -> (PathBuf, PathBuf) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "kiword-mcp-test-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("listen.db");
        let conn = Connection::open(&path).expect("create temp db");
        conn.execute_batch(SCHEMA_SQL).expect("apply schema");
        seed(&conn);
        (dir, path)
    }

    #[test]
    fn overview_resolves_note_image_references_to_absolute_paths() {
        let uuid = "22222222-2222-4222-8222-222222222222";
        let (dir, path) = seeded_db_in_own_dir("overview-attachments", |conn| {
            let id = insert_meeting(conn, "meeting", 1, Some(2));
            conn.execute(
                "UPDATE meetings SET uuid = ?1 WHERE id = ?2",
                rusqlite::params![uuid, id],
            )
            .expect("stamp meeting uuid");
            set_meeting_text(
                conn,
                "user_scratchpad",
                id,
                Some("![board](attachments/22222222-2222-4222-8222-222222222222/abc.png)"),
            );
        });
        let stored = dir.join("attachments").join(uuid).join("abc.png");
        std::fs::create_dir_all(stored.parent().unwrap()).expect("create attachment dir");
        std::fs::write(&stored, b"png").expect("write attachment");

        let server = ListenServer::new(path);
        let overview = overview_json(&server, 1);

        let note = overview["userScratchpad"].as_str().expect("note text");
        assert!(note.contains(stored.to_string_lossy().as_ref()), "{note}");
        assert!(!note.contains("](attachments/22222222-2222-4222-8222-222222222222/abc.png)"), "{note}");
        assert_eq!(
            overview["attachments"],
            serde_json::json!([{ "fileName": "abc.png", "path": stored.to_string_lossy() }]),
        );
    }

    #[test]
    fn overview_reports_no_attachments_for_a_meeting_without_any() {
        let (_dir, path) = seeded_db_in_own_dir("overview-no-attachments", |conn| {
            insert_meeting(conn, "meeting", 1, Some(2));
        });
        let server = ListenServer::new(path);
        let overview = overview_json(&server, 1);

        assert_eq!(overview["attachments"], serde_json::json!([]));
        assert_eq!(overview["userScratchpad"], serde_json::Value::Null);
    }

    #[test]
    fn resolve_note_attachments_leaves_escaping_and_foreign_links_alone() {
        let root = Path::new("/data/attachments");
        for note in [
            "![x](attachments/../../etc/passwd)",
            "![x](https://example.com/attachments/a.png)",
        ] {
            assert_eq!(resolve_note_attachments(note, root), note);
        }
    }
}

/// UTC "YYYY-MM-DD" for a timestamp, the exact inverse of parse_date_to_ms.
fn chrono_date_string(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .expect("timestamp in range")
        .date_naive()
        .format("%Y-%m-%d")
        .to_string()
}
