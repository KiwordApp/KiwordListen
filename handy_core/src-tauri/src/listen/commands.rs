// Tauri commands exposing Listen history (FR-11), capture process discovery
// (FR-1) and the session lifecycle (FR-2/FR-3/FR-9) to the frontend.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::Digest;
use tauri::{AppHandle, Emitter, State};

use super::attachments;
use super::contacts::{ContactEntry, ContactProvider};
use crate::adapters::meeting_detection::win_monitor::MeetingDetectedEvent;
use super::processes::{ensure_process_eligible, list_capture_processes, CaptureProcess};
use super::session::{ListenTranscriptEvent, SessionManager, SessionMode};
use super::status_overlay::ListenSessionStateEvent;
use super::storage::{
    CompanyDetail, CompanySummary, MeetingDetail, MeetingSearchResult, MeetingSpeaker,
    MeetingSummary, MergePreview, PersonDetail, PersonOverview, Space, SpeakerCandidate,
    StorageManager, SummarySection,
};
use crate::settings::{
    get_settings, write_settings, ListenCorrectionBackend, SpeakerAttributionMode,
};

#[derive(Clone, Debug, Serialize, Deserialize, specta::Type, tauri_specta::Event)]
pub struct ListenSpeakersChangedEvent {
    pub meeting_id: i64,
}

pub(super) fn speakers_changed(app: &AppHandle, meeting_id: i64) {
    let _ = tauri_specta::Event::emit(&ListenSpeakersChangedEvent { meeting_id }, app);
}

#[tauri::command]
#[specta::specta]
pub fn listen_list_meeting_speakers(
    storage: State<'_, Arc<StorageManager>>, meeting_id: i64,
) -> Result<Vec<MeetingSpeaker>, String> {
    storage.list_meeting_speakers(meeting_id).map_err(|e| e.to_string())
}

/// Roster names whose mic was open while the cluster spoke, best fit first.
#[tauri::command]
#[specta::specta]
pub fn listen_list_speaker_candidates(
    storage: State<'_, Arc<StorageManager>>, meeting_id: i64, cluster_key: String,
) -> Result<Vec<SpeakerCandidate>, String> {
    storage.speaker_candidates(meeting_id, &cluster_key).map_err(|e| e.to_string())
}

/// `person_id` is the existing person the user selected (the id keeps same-name
/// people apart); `uia_name` is the roster name picked as the candidate and
/// becomes an alias of the person when they are called something else. When no
/// person is selected, `name` resolves to the one person that uniquely holds it
/// or creates a new person.
#[tauri::command]
#[specta::specta]
pub fn listen_rename_meeting_speaker(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64, cluster_key: String, name: String,
    person_id: Option<i64>, uia_name: Option<String>,
) -> Result<(), String> {
    storage
        .rename_meeting_speaker(meeting_id, &cluster_key, &name, person_id, uia_name.as_deref())
        .map_err(|e| e.to_string())?;
    speakers_changed(&app, meeting_id);
    Ok(())
}

/// Accept an automatic name; the automatic naming never changes it afterwards.
#[tauri::command]
#[specta::specta]
pub fn listen_confirm_meeting_speaker(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>, meeting_id: i64, cluster_key: String,
) -> Result<(), String> {
    storage.confirm_meeting_speaker(meeting_id, &cluster_key).map_err(|e| e.to_string())?;
    speakers_changed(&app, meeting_id);
    Ok(())
}

/// Set a cluster back to "Speaker N" and keep the automatic naming away from it.
#[tauri::command]
#[specta::specta]
pub fn listen_clear_meeting_speaker(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>, meeting_id: i64, cluster_key: String,
) -> Result<(), String> {
    storage.clear_meeting_speaker(meeting_id, &cluster_key).map_err(|e| e.to_string())?;
    speakers_changed(&app, meeting_id);
    Ok(())
}

/// Attribute one unresolved transcript line to a person, so a far-side line the
/// live clustering left unknown can be named where it is read. `person_id` is
/// the selected person; without it `name` resolves to one person or creates one.
#[tauri::command]
#[specta::specta]
pub fn listen_assign_meeting_segment(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64, segment_id: i64, name: String, person_id: Option<i64>,
) -> Result<(), String> {
    storage
        .assign_segment_speaker(meeting_id, segment_id, &name, person_id)
        .map_err(|e| e.to_string())?;
    speakers_changed(&app, meeting_id);
    Ok(())
}

/// Attribute several unresolved lines to one person at once: the far-side lines
/// the clustering left unknown are often all one speaker, so this saves naming
/// them one at a time. `person_id` is the selected person; without it `name`
/// resolves to one person or creates one.
#[tauri::command]
#[specta::specta]
pub fn listen_assign_meeting_segments(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64, segment_ids: Vec<i64>, name: String, person_id: Option<i64>,
) -> Result<(), String> {
    storage
        .assign_segments_speaker(meeting_id, &segment_ids, &name, person_id)
        .map_err(|e| e.to_string())?;
    speakers_changed(&app, meeting_id);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn listen_merge_meeting_speakers(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64, from_key: String, into_key: String,
) -> Result<(), String> {
    storage.merge_meeting_speakers(meeting_id, &from_key, &into_key).map_err(|e| e.to_string())?;
    speakers_changed(&app, meeting_id);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn listen_merge_speakers(
    app: AppHandle, storage: State<'_, Arc<StorageManager>>, from_id: i64, into_id: i64,
) -> Result<(), String> {
    let meetings = storage.speaker_meetings(from_id).map_err(|e| e.to_string())?;
    storage.merge_speakers(from_id, into_id).map_err(|e| e.to_string())?;
    for id in meetings {
        speakers_changed(&app, id);
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn list_listen_meetings(
    storage: State<'_, Arc<StorageManager>>,
) -> Result<Vec<MeetingSummary>, String> {
    storage.list_meetings().map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn get_listen_meeting(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
) -> Result<Option<MeetingDetail>, String> {
    storage.get_meeting(meeting_id).map_err(|e| e.to_string())
}

/// Writes the History export (markdown built on the frontend, so its headers
/// follow the UI language) to the path the user picked in the native save
/// dialog. Written through Rust because the fs plugin cannot reach a path
/// outside the app data scope.
#[tauri::command]
#[specta::specta]
pub fn save_listen_export_file(path: String, contents: String) -> Result<(), String> {
    std::fs::write(&path, contents).map_err(|e| e.to_string())
}

/// Upper bound on a scroll-back page, clamped at the IPC boundary so a bad
/// caller can never ask the database for an unbounded slice.
const TRANSCRIPT_PAGE_MAX: u32 = 500;

/// A page of persisted segments immediately older than `before_start_ms`,
/// oldest first. Shaped like the live `ListenTranscriptEvent` so the status
/// overlay can merge stored history and live lines into one list (FR-5).
#[tauri::command]
#[specta::specta]
pub fn get_listen_transcript_page(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    before_start_ms: i64,
    limit: u32,
) -> Result<Vec<ListenTranscriptEvent>, String> {
    let limit = limit.clamp(1, TRANSCRIPT_PAGE_MAX);
    storage
        .meeting_segments_before(meeting_id, before_start_ms, limit)
        .map_err(|e| e.to_string())
        .map(|rows| {
            rows.into_iter()
                .map(|s| ListenTranscriptEvent {
                    meeting_id,
                    start_ms: s.start_ms,
                    end_ms: s.end_ms,
                    text: s.text,
                    speaker: s.speaker_name.or(s.speaker_label),
                    // History rows are persisted too, so corrections can
                    // address them by the same stable id.
                    segment_id: Some(s.id),
                })
                .collect()
        })
}

/// Full-text search over every meeting field (title, transcript, AI summary,
/// note, action items); each result carries the matching places so the UI can
/// jump straight to them.
#[tauri::command]
#[specta::specta]
pub fn search_listen_meetings(
    storage: State<'_, Arc<StorageManager>>,
    query: String,
) -> Result<Vec<MeetingSearchResult>, String> {
    storage.search_meeting_hits(&query).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn delete_listen_meeting(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
) -> Result<(), String> {
    // The attachment directory is keyed by the meeting uuid, which must be
    // resolved before the row is gone.
    let meeting_uuid = storage.meeting_uuid(meeting_id).map_err(|e| e.to_string())?;
    storage.delete_meeting(meeting_id).map_err(|e| e.to_string())?;
    // Best-effort: leftover files must never fail the delete (design: a meeting
    // delete removes its attachment directory).
    if let (Some(meeting_uuid), Ok(root)) = (meeting_uuid, attachments::root(&app)) {
        attachments::remove_meeting(&root, &meeting_uuid);
    }
    Ok(())
}

/// Copy an inserted image into the meeting's attachment directory and return
/// the relative reference the note stores (change
/// `add-listen-note-attachments`; design: the backend owns the path). The
/// same save generates the logical file manifest row (design: manifest rows
/// are written on attachment save); a meeting that refuses the manifest
/// leaves no orphan file.
#[tauri::command]
#[specta::specta]
pub fn save_listen_note_attachment(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    file_name: String,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let root = attachments::root(&app).map_err(|e| e.to_string())?;
    // The stored reference and directory are keyed by the meeting uuid, not
    // the row id (spec: attachments/{meeting_uuid}/).
    let meeting_uuid = storage
        .meeting_uuid(meeting_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "meeting not found".to_string())?;
    let reference =
        attachments::save(&root, &meeting_uuid, &file_name, &bytes).map_err(|e| e.to_string())?;
    let manifest = storage.save_attachment_manifest(
        meeting_id,
        &reference,
        bytes.len() as i64,
        &format!("{:x}", sha2::Sha256::digest(&bytes)),
        attachments::mime_type(&reference),
    );
    if let Err(e) = manifest {
        // The file must never exist without its manifest row: undo the
        // copy, best-effort, and report the failure instead.
        if let Ok(resolved) = attachments::resolve(&root, &reference) {
            let _ = std::fs::remove_file(resolved);
        }
        return Err(e.to_string());
    }
    Ok(reference)
}

/// Absolute path for an `attachments/...` reference, rejected when it would
/// resolve outside the attachments root (design: render through
/// `resolveFileUrl` + the asset protocol).
#[tauri::command]
#[specta::specta]
pub fn resolve_listen_note_attachment(app: AppHandle, reference: String) -> Result<String, String> {
    let root = attachments::root(&app).map_err(|e| e.to_string())?;
    let path = attachments::resolve(&root, &reference).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

/// Delete only a meeting's recording (FR: independent deletion): the transcript,
/// speakers and highlights stay. A no-op when the meeting has no recording.
#[tauri::command]
#[specta::specta]
pub fn delete_listen_meeting_audio(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
) -> Result<(), String> {
    storage.delete_audio(meeting_id).map_err(|e| e.to_string())
}

/// Mark or unmark one transcript line as a highlight (FR-9). Unmarking a line
/// that is not highlighted is not an error.
#[tauri::command]
#[specta::specta]
pub fn set_listen_segment_highlight(
    storage: State<'_, Arc<StorageManager>>,
    segment_id: i64,
    highlighted: bool,
) -> Result<(), String> {
    storage
        .set_segment_highlight(segment_id, highlighted, chrono::Utc::now().timestamp_millis())
        .map_err(|e| e.to_string())
}

/// Rename a meeting from the History detail header (FR-11). Sanitized at the
/// trust boundary: control characters and line breaks become single spaces
/// and the result is trimmed, so a pasted title can never smuggle layout or
/// logging noise into the database. An all-whitespace title is rejected.
#[tauri::command]
#[specta::specta]
pub fn rename_listen_meeting(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    title: String,
) -> Result<(), String> {
    let title =
        normalize_meeting_title(&title).ok_or_else(|| "meeting title cannot be empty".to_string())?;
    storage
        .set_meeting_title(meeting_id, &title)
        .map_err(|e| e.to_string())
}

/// Collapse control characters (including line breaks and tabs) to spaces and
/// trim; `None` when nothing but whitespace is left.
fn normalize_meeting_title(raw: &str) -> Option<String> {
    let collapsed: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = collapsed.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Set or clear the user scratchpad of a meeting (FR-5): `None` clears it.
/// Unknown meeting ids surface as an explicit error string.
#[tauri::command]
#[specta::specta]
pub fn update_listen_meeting_scratchpad(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    scratchpad: Option<String>,
) -> Result<(), String> {
    storage
        .set_meeting_scratchpad(meeting_id, scratchpad)
        .map_err(|e| e.to_string())
}

/// Compare-and-swap summary write (FR-3). Returns false (nothing written)
/// when the stored summary no longer equals `base`. Empty `sections`
/// stores NULL; unknown meeting ids are an error.
#[tauri::command]
#[specta::specta]
pub fn update_listen_meeting_summary(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    base: Vec<SummarySection>,
    sections: Vec<SummarySection>,
) -> Result<bool, String> {
    storage
        .set_meeting_summary(meeting_id, &base, &sections)
        .map_err(|e| e.to_string())
}

/// Toggle one action item's completion (FR-9). The list is AI-owned, but the
/// user checks items off; the change survives a later MCP rewrite because the
/// row keeps its `item_key`. Unknown task ids are an explicit error.
#[tauri::command]
#[specta::specta]
pub fn update_listen_task_status(
    storage: State<'_, Arc<StorageManager>>,
    task_id: i64,
    done: bool,
) -> Result<(), String> {
    storage.set_task_status(task_id, done).map_err(|e| e.to_string())
}

/// Edit one action item's text (FR-9). Empty text is rejected at the IPC
/// boundary so a row can never lose its label; the AI-owned `item_key` stays.
#[tauri::command]
#[specta::specta]
pub fn update_listen_task_text(
    storage: State<'_, Arc<StorageManager>>,
    task_id: i64,
    text: String,
) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("task text cannot be empty".to_string());
    }
    storage.set_task_text(task_id, text).map_err(|e| e.to_string())
}

/// Assign (or clear, with `None`) one action item's assignee as a person
/// (FR-9/D6). A manual pick overrides the AI's voice-cluster guess.
#[tauri::command]
#[specta::specta]
pub fn update_listen_task_assignee(
    storage: State<'_, Arc<StorageManager>>,
    task_id: i64,
    assignee_id: Option<i64>,
) -> Result<(), String> {
    storage.set_task_assignee(task_id, assignee_id).map_err(|e| e.to_string())
}

// Speaker directory CRUD (FR-12). The UI never sees the provider type.

#[tauri::command]
#[specta::specta]
pub fn list_listen_speakers(
    provider: State<'_, Arc<dyn ContactProvider>>,
) -> Result<Vec<ContactEntry>, String> {
    provider.list().map_err(|e| e.to_string())
}

/// The People page list (D5/D6): every person with their companies,
/// participation count and open action-item count, loaded in one pass.
#[tauri::command]
#[specta::specta]
pub fn list_listen_people(
    storage: State<'_, Arc<StorageManager>>,
) -> Result<Vec<PersonOverview>, String> {
    storage.list_people().map_err(|e| e.to_string())
}

/// Everything the People page detail shows for one person (D4/D5/D6).
#[tauri::command]
#[specta::specta]
pub fn get_listen_person(
    storage: State<'_, Arc<StorageManager>>,
    person_id: i64,
) -> Result<PersonDetail, String> {
    storage.person_detail(person_id).map_err(|e| e.to_string())
}

/// The company directory (D5): every company linked to at least one person.
#[tauri::command]
#[specta::specta]
pub fn list_listen_companies(
    storage: State<'_, Arc<StorageManager>>,
) -> Result<Vec<CompanySummary>, String> {
    storage.list_companies().map_err(|e| e.to_string())
}

/// Everything the company view shows for one company, keyed by its domain (D5/D6).
#[tauri::command]
#[specta::specta]
pub fn get_listen_company(
    storage: State<'_, Arc<StorageManager>>,
    domain: String,
) -> Result<CompanyDetail, String> {
    storage.company_detail(&domain).map_err(|e| e.to_string())
}

/// Update a company's display name and notes (D4); the domain is immutable.
#[tauri::command]
#[specta::specta]
pub fn update_listen_company(
    storage: State<'_, Arc<StorageManager>>,
    domain: String,
    name: String,
    notes: Option<String>,
) -> Result<(), String> {
    storage
        .update_company(&domain, &name, notes.as_deref())
        .map_err(|e| e.to_string())
}

/// Every Space (sidebar collections), by name. "My Notes" is the absence of a
/// Space, so the built-in item is not in this list.
#[tauri::command]
#[specta::specta]
pub fn list_listen_spaces(storage: State<'_, Arc<StorageManager>>) -> Result<Vec<Space>, String> {
    storage.list_spaces().map_err(|e| e.to_string())
}

/// Create a Space and return it; a duplicate name is rejected.
#[tauri::command]
#[specta::specta]
pub fn create_listen_space(
    storage: State<'_, Arc<StorageManager>>,
    name: String,
) -> Result<Space, String> {
    storage.create_space(&name).map_err(|e| e.to_string())
}

/// Rename a Space; its meetings follow because they key on its id.
#[tauri::command]
#[specta::specta]
pub fn rename_listen_space(
    storage: State<'_, Arc<StorageManager>>,
    space_id: i64,
    name: String,
) -> Result<(), String> {
    storage.rename_space(space_id, &name).map_err(|e| e.to_string())
}

/// Delete a Space; its meetings fall back to "My Notes".
#[tauri::command]
#[specta::specta]
pub fn delete_listen_space(
    storage: State<'_, Arc<StorageManager>>,
    space_id: i64,
) -> Result<(), String> {
    storage.delete_space(space_id).map_err(|e| e.to_string())
}

/// Move a meeting into a Space (`Some`) or back to "My Notes" (`None`).
#[tauri::command]
#[specta::specta]
pub fn set_listen_meeting_space(
    storage: State<'_, Arc<StorageManager>>,
    meeting_id: i64,
    space_id: Option<i64>,
) -> Result<(), String> {
    storage.set_meeting_folder(meeting_id, space_id).map_err(|e| e.to_string())
}

/// What merging one person into another would fold in (D4): the meetings and
/// identifiers the UI shows in the confirm dialog before `listen_merge_speakers`.
#[tauri::command]
#[specta::specta]
pub fn preview_listen_merge(
    storage: State<'_, Arc<StorageManager>>,
    from_id: i64,
    into_id: i64,
) -> Result<MergePreview, String> {
    storage.merge_preview(from_id, into_id).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn create_listen_speaker(
    provider: State<'_, Arc<dyn ContactProvider>>,
    name: String,
) -> Result<i64, String> {
    provider.create(&name).map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub fn rename_listen_speaker(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    provider: State<'_, Arc<dyn ContactProvider>>,
    speaker_id: i64,
    name: String,
) -> Result<(), String> {
    let meetings = storage.speaker_meetings(speaker_id).map_err(|e| e.to_string())?;
    provider.rename(speaker_id, &name).map_err(|e| e.to_string())?;
    for id in meetings {
        speakers_changed(&app, id);
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn delete_listen_speaker(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    provider: State<'_, Arc<dyn ContactProvider>>,
    speaker_id: i64,
) -> Result<(), String> {
    let meetings = storage.speaker_meetings(speaker_id).map_err(|e| e.to_string())?;
    provider.delete(speaker_id).map_err(|e| e.to_string())?;
    for id in meetings {
        speakers_changed(&app, id);
    }
    Ok(())
}

/// Mark a person as a shared account or back to a real person (D3). The
/// automatic naming stops offering a shared account as a cluster's name.
#[tauri::command]
#[specta::specta]
pub fn set_listen_person_kind(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    person_id: i64,
    kind: String,
) -> Result<(), String> {
    let meetings = storage.speaker_meetings(person_id).map_err(|e| e.to_string())?;
    storage.set_person_kind(person_id, &kind).map_err(|e| e.to_string())?;
    for id in meetings {
        speakers_changed(&app, id);
    }
    Ok(())
}

/// Mark a person as the local user; `None` clears the mark (D3). Setting a new
/// one clears the previous one in the same transaction.
#[tauri::command]
#[specta::specta]
pub fn set_listen_person_self(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    person_id: Option<i64>,
) -> Result<(), String> {
    let meetings = match person_id {
        Some(id) => storage.speaker_meetings(id).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    storage.set_person_self(person_id).map_err(|e| e.to_string())?;
    for id in meetings {
        speakers_changed(&app, id);
    }
    Ok(())
}

/// Attach a hand-entered email to a person (D4). Emails are manual only: the
/// meeting pipeline never writes them.
#[tauri::command]
#[specta::specta]
pub fn add_listen_person_email(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    provider: State<'_, Arc<dyn ContactProvider>>,
    person_id: i64,
    email: String,
) -> Result<(), String> {
    provider.add_email(person_id, &email).map_err(|e| e.to_string())?;
    for id in storage.speaker_meetings(person_id).map_err(|e| e.to_string())? {
        speakers_changed(&app, id);
    }
    Ok(())
}

/// Remove one of a person's emails (D4).
#[tauri::command]
#[specta::specta]
pub fn remove_listen_person_email(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    provider: State<'_, Arc<dyn ContactProvider>>,
    person_id: i64,
    email: String,
) -> Result<(), String> {
    provider.remove_email(person_id, &email).map_err(|e| e.to_string())?;
    for id in storage.speaker_meetings(person_id).map_err(|e| e.to_string())? {
        speakers_changed(&app, id);
    }
    Ok(())
}

// Capture process discovery (FR-1).

/// Picker scope (FR8): Meeting lists only the conferencing apps a provider
/// claims; Lecture/Dictation keep the full eligible list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub enum CaptureProcessKind {
    All,
    Meeting,
}

#[tauri::command]
#[specta::specta]
pub async fn list_listen_capture_processes(
    kind: CaptureProcessKind,
) -> Result<Vec<CaptureProcess>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut processes = list_capture_processes().map_err(|error| error.to_string())?;
        if matches!(kind, CaptureProcessKind::Meeting) {
            processes.retain(|p| crate::adapters::meeting_detection::matches_any_executable(&p.executable_name));
        }
        #[cfg(windows)]
        for process in &mut processes {
            process.icon_url = super::processes::process_icon(process.process_id);
        }
        Ok(processes)
    })
    .await
    .map_err(|error| error.to_string())?
}

// Meeting auto-detection (FR5): user dismissal of the overlay prompt card.
// Delegates to the monitor's state machine; a no-op when no matching card
// is visible.

#[tauri::command]
#[specta::specta]
pub fn dismiss_meeting_prompt(app: AppHandle, provider_id: String, process_id: u32) {
    #[cfg(windows)]
    crate::adapters::meeting_detection::win_monitor::dismiss(&app, &provider_id, process_id);
    #[cfg(not(windows))]
    let _ = (&app, &provider_id, process_id);
}

/// Snapshot of the visible meeting-start prompt for overlay (re)initialization;
/// `None` when no card is showing. The one-shot detection events cannot reach
/// a webview whose listeners are not up yet (startup race, reload).
#[tauri::command]
#[specta::specta]
pub fn get_pending_meeting_prompt() -> Option<MeetingDetectedEvent> {
    #[cfg(windows)]
    return crate::adapters::meeting_detection::win_monitor::pending_prompt();
    #[cfg(not(windows))]
    return None;
}

/// FR12: enable/disable automatic meeting detection. Persisted in the
/// regular settings store; the monitor re-reads it every tick (≤3 s), so
/// the toggle applies without a restart.
#[tauri::command]
#[specta::specta]
pub fn change_auto_detect_meetings_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = crate::settings::get_settings(&app);
    settings.auto_detect_meetings = enabled;
    crate::settings::write_settings(&app, settings);

    // Turning detection off drops the monitor's stale entries so a
    // long-lived conference process (e.g. Teams) cannot carry a previous
    // meeting's subject into a later manual start.
    #[cfg(windows)]
    if !enabled {
        crate::adapters::meeting_detection::win_monitor::clear(&app);
    }

    // Notify the frontend (settingsStore refreshes on this event).
    let _ = app.emit(
        "settings-changed",
        serde_json::json!({
            "setting": "auto_detect_meetings",
            "value": enabled
        }),
    );

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn listen_set_speaker_attribution_mode(app: AppHandle, mode: SpeakerAttributionMode) {
    let mut settings = crate::settings::get_settings(&app);
    settings.speaker_attribution_mode = mode;
    crate::settings::write_settings(&app, settings);
    let _ = app.emit("settings-changed", serde_json::json!({
        "setting": "speaker_attribution_mode", "value": mode
    }));
}

/// D9: master switch for saved recordings. Off means a new session creates no
/// recorder at all, so nothing is written to disk. Re-read at every session
/// start, so the toggle applies to the next recording without a restart.
#[tauri::command]
#[specta::specta]
pub fn change_save_recordings_setting(app: AppHandle, enabled: bool) -> Result<(), String> {
    let mut settings = crate::settings::get_settings(&app);
    settings.save_recordings = enabled;
    crate::settings::write_settings(&app, settings);
    let _ = app.emit("settings-changed", serde_json::json!({
        "setting": "save_recordings", "value": enabled
    }));
    Ok(())
}

/// D9: how many days a recording is kept; `None` keeps them indefinitely. The
/// sweep runs at startup, so a change takes effect on the next launch.
#[tauri::command]
#[specta::specta]
pub fn change_retention_days_setting(app: AppHandle, days: Option<u32>) -> Result<(), String> {
    let mut settings = crate::settings::get_settings(&app);
    settings.retention_days = days.filter(|d| *d > 0);
    crate::settings::write_settings(&app, settings);
    let _ = app.emit("settings-changed", serde_json::json!({
        "setting": "retention_days", "value": days
    }));
    Ok(())
}

// Session lifecycle (FR-2/FR-3/FR-9). The command boundary validates the
// arguments (mode/PID pairing and current eligibility); state legality is
// enforced by the state machine in `session.rs`.

/// Command-boundary validation of the mode/PID pairing: Lecture requires a
/// target application; Meeting accepts an optional one (a pid-less meeting
/// records the system mix); Dictation accepts an optional one too (its
/// loopback track joins the mic).
fn validate_mode_pid(mode: SessionMode, process_id: Option<u32>) -> Result<(), &'static str> {
    if matches!(mode, SessionMode::Lecture) && process_id.is_none() {
        return Err("this mode requires selecting a target application");
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn start_listen_session(
    app: AppHandle,
    manager: State<'_, SessionManager>,
    mode: SessionMode,
    process_id: Option<u32>,
    folder_id: Option<i64>,
) -> Result<(), String> {
    // FR-2: Lecture requires a target application. Meeting and Dictation
    // accept an optional one (a pid-less meeting records the device mix).
    // Any provided PID must still be eligible at the moment capture starts
    // (the picker list may have gone stale while the user was looking at it).
    validate_mode_pid(mode, process_id).map_err(|e| e.to_string())?;
    if let Some(pid) = process_id {
        ensure_process_eligible(pid).map_err(|e| e.to_string())?;
    }
    manager
        .start(&app, mode, process_id, folder_id)
        .await
        .map_err(|e| e.to_string())
}

/// Start an offline import session from a local audio or video file. The file
/// is decoded to 16 kHz mono before the session starts, so an unsupported file
/// is rejected with the shared decoder message and leaves no meeting behind.
/// Progress and outcome arrive through the existing `ListenSessionStateEvent`
/// (`Recording` while the file streams in, then `Finalizing`/`Done`), so the
/// meeting UI keeps its single source of truth.
#[tauri::command]
#[specta::specta]
pub async fn start_listen_import_session(
    app: AppHandle,
    manager: State<'_, SessionManager>,
    file_path: String,
) -> Result<(), String> {
    if file_path.trim().is_empty() {
        return Err("no audio file selected".to_string());
    }
    manager
        .start_import(&app, std::path::Path::new(&file_path))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn pause_listen_session(
    app: AppHandle,
    manager: State<'_, SessionManager>,
) -> Result<(), String> {
    manager.pause(&app).await.map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn resume_listen_session(
    app: AppHandle,
    manager: State<'_, SessionManager>,
) -> Result<(), String> {
    manager.resume(&app).await.map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn stop_listen_session(
    app: AppHandle,
    manager: State<'_, SessionManager>,
) -> Result<(), String> {
    manager.stop(&app).await.map_err(|e| e.to_string())
}

/// Cancel never fails: it tears the session down and discards the buffer
/// (P6: safe on every exit path).
#[tauri::command]
#[specta::specta]
pub async fn cancel_listen_session(
    app: AppHandle,
    manager: State<'_, SessionManager>,
) -> Result<(), String> {
    manager.cancel(&app).await;
    Ok(())
}

/// Authoritative session snapshot for UI initialization; afterwards the
/// `ListenSessionStateEvent` keeps the UI in sync, so no session state is
/// duplicated in the frontend.
#[tauri::command]
#[specta::specta]
pub fn get_listen_session_state(
    app: AppHandle,
    manager: State<'_, SessionManager>,
) -> ListenSessionStateEvent {
    let mic_gate = manager.mic_gate_state();
    let (overlay_visible, capture_source, mic_unavailable) = manager.overlay_details();
    ListenSessionStateEvent {
        overlay_visible,
        mic_unavailable,
        capture_source,
        state: manager.state(),
        mode: manager.mode(),
        mic_gated: mic_gate.map(|(gated, _)| gated),
        mic_auto_suspended: mic_gate.filter(|(gated, _)| *gated).map(|(_, auto)| auto),
        overlay_position: crate::settings::get_settings(&app).overlay_position,
    }
}

/// Manual mic-gate toggle (the status overlay badge click): `true` drops the
/// mic track from the mix, `false` resumes it. Only valid while a mixed
/// (Meeting) session is live.
#[tauri::command]
#[specta::specta]
pub fn set_listen_mic_gate(
    app: AppHandle,
    manager: State<'_, SessionManager>,
    gated: bool,
) -> Result<(), String> {
    manager.set_mic_gate(&app, gated).map_err(|e| e.to_string())
}

// Paragraph-correction settings writers. Each one mirrors the plain
// `change_*_setting` pattern used across the app: read, patch one field,
// persist. `listen_correction_prompts` has no writer because templates are
// read-only in the UI (they share the post-processing prompt store).
#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_enabled_setting(
    app: AppHandle, enabled: bool,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_enabled = enabled;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_backend_setting(
    app: AppHandle, backend: ListenCorrectionBackend,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_backend = backend;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_agent_id_setting(
    app: AppHandle, agent_id: String,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_agent_id = agent_id;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_provider_id_setting(
    app: AppHandle, provider_id: String,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_provider_id = provider_id;
    write_settings(&app, settings);
    Ok(())
}

/// Replaces the whole per-provider model override map; the settings UI always
/// edits one entry on top of the current map, so a full swap stays atomic.
#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_models_setting(
    app: AppHandle, models: std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_models = models;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_selected_prompt_setting(
    app: AppHandle, prompt_id: Option<String>,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_selected_prompt_id = prompt_id;
    write_settings(&app, settings);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn change_listen_correction_batch_lines_setting(
    app: AppHandle, lines: u32,
) -> Result<(), String> {
    let mut settings = get_settings(&app);
    settings.listen_correction_batch_lines = lines;
    write_settings(&app, settings);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::normalize_meeting_title;

    #[test]
    fn meeting_title_keeps_printable_text_and_trims_edges() {
        assert_eq!(
            normalize_meeting_title("  Sprint planning  ").as_deref(),
            Some("Sprint planning")
        );
    }

    #[test]
    fn meeting_title_flattens_control_characters_to_spaces() {
        assert_eq!(
            normalize_meeting_title("line one\nline two\ttabbed\r\n").as_deref(),
            Some("line one line two tabbed")
        );
    }

    #[test]
    fn empty_or_whitespace_meeting_title_is_rejected() {
        assert_eq!(normalize_meeting_title(""), None);
        assert_eq!(normalize_meeting_title("   \n\t "), None);
    }

    /// Only Lecture keeps the hard PID gate; Meeting (device mix) and
    /// Dictation (mic-only) both start without a selection.
    #[test]
    fn lecture_requires_a_pid_but_meeting_and_dictation_do_not() {
        use super::SessionMode;
        use super::validate_mode_pid;
        assert!(validate_mode_pid(SessionMode::Lecture, None).is_err());
        assert!(validate_mode_pid(SessionMode::Lecture, Some(42)).is_ok());
        assert!(validate_mode_pid(SessionMode::Meeting, None).is_ok());
        assert!(validate_mode_pid(SessionMode::Meeting, Some(42)).is_ok());
        assert!(validate_mode_pid(SessionMode::Dictation, None).is_ok());
    }
}
