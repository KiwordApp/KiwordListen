//! Tauri commands for the Agent Chat module (design D1/D5/D7).
//!
//! Catalog availability runs a CLI version probe, so both catalog commands hop
//! onto a blocking thread instead of stalling the async runtime. Session
//! commands validate input at the boundary (design D10) and delegate runtime
//! work to [`AgentChatManager`]; privacy-sensitive errors never echo prompts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauri::{AppHandle, State};

use super::attachments::{self, AgentAttachment};
use super::availability::{self, AgentCatalogItem};
use super::catalog::{self, AgentModelOption, AgentPermissionMode};
use super::manager::{AgentChatManager, ChatError, SendOutcome};
use super::store::{AgentSession, StoredAgentMessage};
use super::validate::{validate_cwd, validate_title};
use crate::listen::storage::StorageManager;

/// Returns the supported agent catalog with cached availability.
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_list_catalog() -> Result<Vec<AgentCatalogItem>, String> {
    tauri::async_runtime::spawn_blocking(availability::list_catalog)
        .await
        .map_err(|error| error.to_string())
}

/// Re-runs CLI detection and returns the refreshed catalog.
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_refresh_catalog() -> Result<Vec<AgentCatalogItem>, String> {
    tauri::async_runtime::spawn_blocking(availability::refresh_catalog)
        .await
        .map_err(|error| error.to_string())
}

/// Lists the selectable models for one installed agent (empty when the agent
/// only offers its own default).
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_list_models(agent: String) -> Result<Vec<AgentModelOption>, String> {
    let entry = catalog::find(&agent).ok_or_else(|| format!("unknown agent {agent}"))?;
    super::adapters::list_models(&entry)
        .await
        .map_err(|error| error.to_string())
}

/// All conversations, pinned first, then most recently updated.
#[tauri::command]
#[specta::specta]
pub fn listen_agent_list_sessions(
    storage: State<'_, Arc<StorageManager>>,
) -> Result<Vec<AgentSession>, String> {
    storage
        .list_agent_sessions()
        .map_err(|error| error.to_string())
}

/// Creates a conversation bound to an existing working directory. The title
/// starts empty and is derived from the first user message (design D5).
#[tauri::command]
#[specta::specta]
pub fn listen_agent_create_session(
    storage: State<'_, Arc<StorageManager>>,
    cwd: String,
    agent: String,
) -> Result<AgentSession, String> {
    validate_cwd(Path::new(&cwd)).map_err(|error| error.to_string())?;
    if catalog::find(&agent).is_none() {
        return Err(format!("unknown agent {agent}"));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp_millis();
    storage
        .create_agent_session(&id, "", &cwd, &agent, now)
        .map_err(|error| error.to_string())
}

/// Renames a conversation; the title is trimmed and bounded.
#[tauri::command]
#[specta::specta]
pub fn listen_agent_rename_session(
    storage: State<'_, Arc<StorageManager>>,
    session_id: String,
    title: String,
) -> Result<(), String> {
    let title = validate_title(&title).map_err(|error| error.to_string())?;
    storage
        .rename_agent_session(&session_id, &title)
        .map_err(|error| error.to_string())
}

/// Pins or unpins a conversation in the session list.
#[tauri::command]
#[specta::specta]
pub fn listen_agent_set_session_pinned(
    storage: State<'_, Arc<StorageManager>>,
    session_id: String,
    pinned: bool,
) -> Result<(), String> {
    storage
        .set_agent_session_pinned(&session_id, pinned)
        .map_err(|error| error.to_string())
}

/// Sets or clears the unread marker of a conversation.
#[tauri::command]
#[specta::specta]
pub fn listen_agent_set_session_unread(
    storage: State<'_, Arc<StorageManager>>,
    session_id: String,
    unread: bool,
) -> Result<(), String> {
    storage
        .set_agent_session_unread(&session_id, unread)
        .map_err(|error| error.to_string())
}

/// Deletes a conversation: denies pending permissions, stops its running turn,
/// then removes its rows, native handles, and local attachment directory.
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_delete_session(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    manager: State<'_, Arc<AgentChatManager>>,
    session_id: String,
) -> Result<(), String> {
    manager.close_session(&session_id).await;
    storage
        .delete_agent_session(&session_id)
        .map_err(|error| error.to_string())?;
    if let Ok(root) = attachments::root(&app) {
        attachments::remove_session(&root, &session_id);
    }
    Ok(())
}

/// Copies dropped or picked files into the conversation's local attachment
/// directory and returns their stored names for the next message.
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_save_attachments(
    app: AppHandle,
    storage: State<'_, Arc<StorageManager>>,
    session_id: String,
    paths: Vec<String>,
) -> Result<Vec<AgentAttachment>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    storage
        .agent_session(&session_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("session {session_id} not found"))?;
    let root = attachments::root(&app).map_err(|error| error.to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        let sources: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        attachments::save(&root, &session_id, &sources).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Drops one staged attachment that was never sent.
#[tauri::command]
#[specta::specta]
pub fn listen_agent_remove_attachment(
    app: AppHandle,
    session_id: String,
    file_name: String,
) -> Result<(), String> {
    let root = attachments::root(&app).map_err(|error| error.to_string())?;
    attachments::remove(&root, &session_id, &file_name).map_err(|error| error.to_string())
}

/// Messages of a conversation in order. Opening a conversation clears its
/// unread marker (task 9.1).
#[tauri::command]
#[specta::specta]
pub fn listen_agent_session_messages(
    storage: State<'_, Arc<StorageManager>>,
    session_id: String,
) -> Result<Vec<StoredAgentMessage>, String> {
    let session = storage
        .agent_session(&session_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("session {session_id} not found"))?;
    if session.unread {
        storage
            .set_agent_session_unread(&session_id, false)
            .map_err(|error| error.to_string())?;
    }
    storage
        .list_agent_messages(&session_id)
        .map_err(|error| error.to_string())
}

/// Sends one user message; `agent` switches the conversation to that agent
/// for this turn when provided (design D6), `model` overrides the model,
/// `permission_mode` selects the turn's permission policy, and `attachments`
/// names files already saved by [`listen_agent_save_attachments`].
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_send_message(
    app: AppHandle,
    manager: State<'_, Arc<AgentChatManager>>,
    session_id: String,
    prompt: String,
    agent: Option<String>,
    model: Option<String>,
    permission_mode: Option<AgentPermissionMode>,
    attachments: Vec<String>,
) -> Result<SendOutcome, String> {
    let resolved = if attachments.is_empty() {
        Vec::new()
    } else {
        let root = super::attachments::root(&app).map_err(|error| error.to_string())?;
        super::attachments::resolve_for_send(&root, &session_id, &attachments)
            .map_err(|error| error.to_string())?
    };
    manager
        .send_message_with_options(
            &session_id,
            &prompt,
            agent.as_deref(),
            model.as_deref(),
            permission_mode,
            resolved,
        )
        .await
        .map_err(|error| error.to_string())
}

/// Stops the running turn; stopping an idle conversation is a no-op.
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_stop_turn(
    manager: State<'_, Arc<AgentChatManager>>,
    session_id: String,
) -> Result<(), String> {
    match manager.stop_turn(&session_id).await {
        Ok(()) | Err(ChatError::NotRunning(_)) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

/// Answers a pending permission request of the running turn.
#[tauri::command]
#[specta::specta]
pub async fn listen_agent_answer_permission(
    manager: State<'_, Arc<AgentChatManager>>,
    session_id: String,
    permission_id: String,
    option_id: String,
) -> Result<(), String> {
    manager
        .answer_permission(&session_id, &permission_id, &option_id)
        .await
        .map_err(|error| error.to_string())
}
