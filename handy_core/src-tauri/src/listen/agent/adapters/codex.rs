//! Codex adapter: long-lived `codex app-server` JSON-RPC over stdio (design D3).
//!
//! Handshake: `initialize` → `thread/start` (or `thread/resume` with the
//! stored thread id) → `turn/start`; the server streams notifications and
//! ends the turn with `turn/completed`. Server approval requests map to
//! `PermissionRequested` and are answered with a Codex decision.
//!
//! Observed against codex-cli 0.175.0: `initialize`, `thread/start`,
//! `turn/start` and the userMessage item notifications. Tool items, streaming
//! `item/agentMessage/delta` notifications, `turn/completed` and server
//! approval requests follow the documented app-server schema; unknown
//! notifications are ignored.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use super::{
    build_command, compact_json, is_terminal_event, lock, truncate_chars, IncomingMessage,
    JsonRpcConnection, RpcMessageHandler, RpcResponder, TurnGate,
};
use crate::listen::agent::catalog::{AgentCatalogEntry, AgentModelOption, AgentPermissionMode};
use crate::listen::agent::event::{
    AdapterError, AgentAdapter, AgentEvent, PermissionOption, TurnRequest, PERMISSION_DENY_OPTION,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(5);
const PERMISSION_DETAIL_MAX_CHARS: usize = 2000;

/// Whole-turn budget for one correction request; the queue treats a timeout
/// like any other failure (KeepCurrent), so the loop never stalls on a CLI.
const CORRECTION_TIMEOUT: Duration = Duration::from_secs(120);

/// Approval decisions the app-server accepts in a response.
const APPROVAL_DECISIONS: [(&str, &str); 4] = [
    ("accept", "Allow"),
    ("acceptForSession", "Allow for session"),
    ("decline", "Decline"),
    ("cancel", "Cancel"),
];

/// MCP tool-call approvals arrive as `mcpServer/elicitation/request` with
/// `_meta.codex_approval_kind == "mcp_tool_call"` and accept these decisions.
const MCP_APPROVAL_DECISIONS: [&str; 3] = ["accept", "acceptForSession", "cancel"];

/// How the pending permission request must be answered on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalReply {
    /// `item/commandExecution/requestApproval` and file-change approvals:
    /// `{ "decision": "..." }`.
    Decision,
    /// MCP tool-call approval via MCP elicitation:
    /// `{ "action": "accept" | "cancel", "content": null, "_meta": ... }`.
    McpElicitation,
}

struct PendingApproval {
    request_id: Value,
    reply: ApprovalReply,
}

struct CodexState {
    gate: TurnGate,
    permissions: Mutex<HashMap<String, PendingApproval>>,
    next_permission: AtomicU64,
    /// Deltas arrived for the current agentMessage item.
    streamed_text: AtomicBool,
    thread_id: Mutex<Option<String>>,
    turn_id: Mutex<Option<String>>,
}

impl CodexState {
    fn new() -> Self {
        Self {
            gate: TurnGate::new(),
            permissions: Mutex::new(HashMap::new()),
            next_permission: AtomicU64::new(0),
            streamed_text: AtomicBool::new(false),
            thread_id: Mutex::new(None),
            turn_id: Mutex::new(None),
        }
    }
}

/// Lists the models the installed Codex reports through `model/list`.
pub async fn list_models(entry: &AgentCatalogEntry) -> Result<Vec<AgentModelOption>, AdapterError> {
    let mut command = build_command(entry, &[])?;
    if let Ok(cwd) = std::env::current_dir() {
        command.current_dir(cwd);
    }
    let handler: RpcMessageHandler = Arc::new(|_: IncomingMessage, _: RpcResponder| {});
    let connection = JsonRpcConnection::spawn(command, handler)?;
    let result: Result<Vec<AgentModelOption>, AdapterError> = async {
        tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            connection.request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "kiword-listen",
                        "title": "Listen",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ),
        )
        .await
        .map_err(|_| AdapterError::Protocol)?
        .map_err(|_| AdapterError::Protocol)?;

        let mut models: Vec<AgentModelOption> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..10 {
            let mut params = json!({"limit": 100, "includeHidden": false});
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let page =
                tokio::time::timeout(REQUEST_TIMEOUT, connection.request("model/list", params))
                    .await
                    .map_err(|_| AdapterError::Protocol)?
                    .map_err(|_| AdapterError::Protocol)?;
            let (page_models, next) = parse_model_page(&page);
            for model in page_models {
                if !models.iter().any(|existing| existing.id == model.id) {
                    models.push(model);
                }
            }
            match next {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        mark_default_model(&mut models);
        Ok(models)
    }
    .await;
    connection.shutdown().await;
    result
}

/// Parses one `model/list` page into model options and the next cursor.
fn parse_model_page(page: &Value) -> (Vec<AgentModelOption>, Option<String>) {
    let models = page
        .get("data")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().filter_map(parse_model_row).collect())
        .unwrap_or_default();
    let next = page
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_string);
    (models, next)
}

/// Parses one `model/list` row; hidden and malformed rows are skipped.
fn parse_model_row(row: &Value) -> Option<AgentModelOption> {
    if row.get("hidden").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let id = row
        .get("model")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .or_else(|| {
            row.get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
        })?;
    let label = row
        .get("displayName")
        .and_then(Value::as_str)
        .filter(|label| !label.trim().is_empty())
        .unwrap_or(id);
    let description = row
        .get("description")
        .and_then(Value::as_str)
        .filter(|description| !description.trim().is_empty())
        .map(str::to_string);
    Some(AgentModelOption {
        id: id.to_string(),
        label: label.to_string(),
        description,
        is_default: row
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Marks the first model as default when the agent marked none.
fn mark_default_model(models: &mut [AgentModelOption]) {
    if models.is_empty() || models.iter().any(|model| model.is_default) {
        return;
    }
    models[0].is_default = true;
}

/// Runs one isolated correction turn (task 3.3): a throwaway connection with
/// an ephemeral thread (no chat history), an empty MCP config, no approvals
/// and a read-only offline sandbox. Mirrors [`list_models`]: the connection
/// lives for this request only and is shut down afterwards.
pub(super) async fn run_correction(
    entry: &AgentCatalogEntry,
    prompt: &str,
    cwd: &Path,
) -> Result<String, AdapterError> {
    let mut command = build_command(entry, &[])?;
    command.current_dir(cwd);
    let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let deltas = Arc::new(Mutex::new(String::new()));
    let handler_deltas = Arc::clone(&deltas);
    let handler: RpcMessageHandler = Arc::new(move |message, responder| match message {
        IncomingMessage::Notification { method, params } => match method.as_str() {
            "item/agentMessage/delta" => {
                if let Some(delta) = params.get("delta").and_then(Value::as_str) {
                    lock(&handler_deltas).push_str(delta);
                }
            }
            "turn/completed" => {
                // The final agentMessage item is authoritative; accumulated
                // deltas are the fallback for servers that omit the item.
                let answer = correction_answer_text(&params).or_else(|| {
                    let text = lock(&handler_deltas).clone();
                    (!text.trim().is_empty()).then_some(text)
                });
                let _ = answer_tx.send(answer.ok_or(AdapterError::Protocol));
            }
            _ => {}
        },
        // The child died before settling the turn.
        IncomingMessage::Closed => {
            let _ = answer_tx.send(Err(AdapterError::Protocol));
        }
        IncomingMessage::Request { id, .. } => {
            // Approvals cannot happen under `approvalPolicy: "never"`; decline
            // anything that still arrives so the turn keeps moving.
            responder.respond_error(id, -32601, "method not supported");
        }
    });
    let connection = JsonRpcConnection::spawn(command, handler)?;

    let result: Result<String, AdapterError> = async {
        tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            connection.request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "kiword-listen",
                        "title": "Listen",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ),
        )
        .await
        .map_err(|_| AdapterError::Protocol)?
        .map_err(|_| AdapterError::Protocol)?;

        let thread = tokio::time::timeout(
            REQUEST_TIMEOUT,
            connection.request(
                "thread/start",
                json!({
                    "cwd": cwd.to_string_lossy(),
                    "ephemeral": true,
                    "config": { "mcp_servers": {} },
                }),
            ),
        )
        .await
        .map_err(|_| AdapterError::Protocol)?
        .map_err(|_| AdapterError::Protocol)?;
        let thread_id = thread
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(AdapterError::Protocol)?
            .to_string();

        tokio::time::timeout(
            REQUEST_TIMEOUT,
            connection.request("turn/start", correction_turn_params(&thread_id, prompt)),
        )
        .await
        .map_err(|_| AdapterError::Protocol)?
        .map_err(|_| AdapterError::Protocol)?;

        // The answer arrives through the notification handler.
        tokio::time::timeout(CORRECTION_TIMEOUT, answer_rx.recv())
            .await
            .map_err(|_| AdapterError::Protocol)?
            .ok_or(AdapterError::Protocol)?
    }
    .await;
    connection.shutdown().await;
    result
}

/// Builds the locked-down `turn/start` params for one correction turn
/// (task 3.3): no approvals, a read-only sandbox without network access and
/// no plugins, on top of the ephemeral thread's empty MCP config.
fn correction_turn_params(thread_id: &str, prompt: &str) -> Value {
    json!({
        "threadId": thread_id,
        "input": [{ "type": "text", "text": prompt }],
        "approvalPolicy": "never",
        "sandboxPolicy": { "type": "readOnly", "networkAccess": false },
        "disabledPluginIds": [],
    })
}

/// Extracts the final answer from a `turn/completed` notification: the last
/// non-empty `agentMessage` item, from either the top-level or the embedded
/// `turn` object.
fn correction_answer_text(params: &Value) -> Option<String> {
    let items = params
        .get("items")
        .or_else(|| params.pointer("/turn/items"))?
        .as_array()?;
    items
        .iter()
        .rev()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("agentMessage"))
        .find_map(|item| {
            item.get("text")
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|text| !text.trim().is_empty())
        })
}

/// Applies one turn's permission override (`approvalPolicy`,
/// `approvalsReviewer`, `sandboxPolicy`) to `turn/start` params. Codex has no
/// edits-only mode, so `accept-edits` maps to `ask`, matching Orca's table.
fn apply_turn_permission(params: &mut Value, mode: AgentPermissionMode) {
    let fields = match mode {
        AgentPermissionMode::Ask | AgentPermissionMode::AcceptEdits => json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "sandboxPolicy": { "type": "readOnly" },
        }),
        AgentPermissionMode::Auto => json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "auto_review",
            "sandboxPolicy": {
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false,
            },
        }),
        AgentPermissionMode::FullAccess => json!({
            "approvalPolicy": "never",
            "sandboxPolicy": { "type": "dangerFullAccess" },
        }),
    };
    if let (Some(target), Some(fields)) = (params.as_object_mut(), fields.as_object()) {
        for (key, value) in fields {
            target.insert(key.clone(), value.clone());
        }
    }
}

pub struct CodexAdapter {
    entry: AgentCatalogEntry,
    state: Arc<CodexState>,
    connection: tokio::sync::Mutex<Option<Arc<JsonRpcConnection>>>,
}

impl CodexAdapter {
    pub fn new(entry: AgentCatalogEntry) -> Self {
        Self {
            entry,
            state: Arc::new(CodexState::new()),
            connection: tokio::sync::Mutex::new(None),
        }
    }

    /// Returns the warm connection, spawning and initializing one when absent
    /// or closed.
    async fn ensure_connection(&self, cwd: &Path) -> Result<Arc<JsonRpcConnection>, AdapterError> {
        let mut guard = self.connection.lock().await;
        if let Some(connection) = guard.as_ref() {
            if !connection.is_closed() {
                return Ok(Arc::clone(connection));
            }
        }
        *guard = None;

        let mut command = build_command(&self.entry, &[])?;
        command.current_dir(cwd);
        let state = Arc::clone(&self.state);
        let handler: RpcMessageHandler = Arc::new(move |message, responder| {
            handle_codex_message(&state, message, responder);
        });
        let connection = JsonRpcConnection::spawn(command, handler)?;

        let initialized = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            connection.request(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "kiword-listen",
                        "title": "Listen",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ),
        )
        .await;
        match initialized {
            Ok(Ok(_)) => {}
            _ => {
                connection.shutdown().await;
                return Err(AdapterError::Protocol);
            }
        }
        *guard = Some(Arc::clone(&connection));
        Ok(connection)
    }

    /// Opens the conversation's thread: resumes the stored id when possible,
    /// otherwise starts a new thread and reports its id as the native handle.
    async fn ensure_thread(
        &self,
        connection: &JsonRpcConnection,
        request: &TurnRequest,
    ) -> Result<String, AdapterError> {
        let cwd = request.cwd.to_string_lossy().to_string();
        if let Some(native_id) = &request.native_id {
            let resume = tokio::time::timeout(
                REQUEST_TIMEOUT,
                connection.request("thread/resume", json!({"threadId": native_id, "cwd": cwd})),
            )
            .await;
            if let Ok(Ok(value)) = resume {
                let thread_id = value
                    .pointer("/thread/id")
                    .and_then(Value::as_str)
                    .unwrap_or(native_id.as_str())
                    .to_string();
                return Ok(thread_id);
            }
        }
        let value = tokio::time::timeout(
            REQUEST_TIMEOUT,
            connection.request("thread/start", json!({"cwd": cwd})),
        )
        .await
        .map_err(|_| AdapterError::Protocol)?
        .map_err(|_| AdapterError::Protocol)?;
        let thread_id = value
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(AdapterError::Protocol)?
            .to_string();
        self.state.gate.emit(AgentEvent::SessionNativeId {
            native_id: thread_id.clone(),
        });
        Ok(thread_id)
    }
}

#[async_trait]
impl AgentAdapter for CodexAdapter {
    async fn start_turn(
        &self,
        request: TurnRequest,
        events: UnboundedSender<AgentEvent>,
    ) -> Result<(), AdapterError> {
        let end_rx = self.state.gate.begin(events);
        self.state.streamed_text.store(false, Ordering::SeqCst);
        *lock(&self.state.thread_id) = None;
        *lock(&self.state.turn_id) = None;
        lock(&self.state.permissions).clear();

        let result: Result<(), AdapterError> = async {
            let connection = self.ensure_connection(&request.cwd).await?;
            let thread_id = self.ensure_thread(&connection, &request).await?;
            *lock(&self.state.thread_id) = Some(thread_id.clone());

            let mut turn_params = json!({
                "threadId": thread_id,
                "input": [{"type": "text", "text": request.prompt}],
            });
            apply_turn_permission(
                &mut turn_params,
                request.permission_mode.unwrap_or(AgentPermissionMode::Ask),
            );
            if let Some(model) = request
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                turn_params["model"] = json!(model);
            }
            let response = tokio::time::timeout(
                REQUEST_TIMEOUT,
                connection.request("turn/start", turn_params),
            )
            .await
            .map_err(|_| AdapterError::Protocol)?
            .map_err(|_| AdapterError::Protocol)?;
            if let Some(turn_id) = response
                .pointer("/turn/id")
                .and_then(Value::as_str)
                .map(str::to_string)
            {
                *lock(&self.state.turn_id) = Some(turn_id);
            }
            let _ = end_rx.await;
            Ok(())
        }
        .await;

        self.state.gate.clear();
        *lock(&self.state.turn_id) = None;
        lock(&self.state.permissions).clear();
        result
    }

    async fn cancel_turn(&self) -> Result<(), AdapterError> {
        if !self.state.gate.has_active() {
            return Err(AdapterError::NotRunning);
        }
        let Some(thread_id) = lock(&self.state.thread_id).clone() else {
            return Err(AdapterError::NotRunning);
        };
        let Some(connection) = self.connection.lock().await.clone() else {
            return Err(AdapterError::NotRunning);
        };
        if connection.is_closed() {
            return Err(AdapterError::NotRunning);
        }
        self.state.gate.cancel();
        let mut params = json!({"threadId": thread_id});
        if let Some(turn_id) = lock(&self.state.turn_id).clone() {
            params["turnId"] = json!(turn_id);
        }
        // Errors are ignored: the manager force-kills the child after the
        // grace period when the protocol does not settle the turn.
        let _ = tokio::time::timeout(
            INTERRUPT_TIMEOUT,
            connection.request("turn/interrupt", params),
        )
        .await;
        Ok(())
    }

    async fn answer_permission(
        &self,
        permission_id: &str,
        option_id: &str,
    ) -> Result<(), AdapterError> {
        let Some(pending) = lock(&self.state.permissions).remove(permission_id) else {
            return Err(AdapterError::PermissionNotFound);
        };
        let Some(response) = approval_response(pending.reply, option_id) else {
            lock(&self.state.permissions).insert(permission_id.to_string(), pending);
            return Err(AdapterError::Protocol);
        };
        let Some(connection) = self.connection.lock().await.clone() else {
            return Err(AdapterError::Protocol);
        };
        connection.respond(pending.request_id, response);
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), AdapterError> {
        let connection = self.connection.lock().await.take();
        if let Some(connection) = connection {
            connection.shutdown().await;
        }
        Ok(())
    }
}

/// Maps one inbound app-server message onto the turn's events and responses.
fn handle_codex_message(state: &CodexState, message: IncomingMessage, responder: RpcResponder) {
    match message {
        IncomingMessage::Closed => {
            if state.gate.is_cancelled() {
                state.gate.finish(AgentEvent::TurnStopped);
            } else {
                state.gate.emit(AgentEvent::ProcessExited { code: None });
                state.gate.finish(AgentEvent::TurnFailed {
                    code: "processExited".to_string(),
                });
            }
        }
        IncomingMessage::Notification { method, params } => {
            for event in translate_notification(&method, &params, state) {
                if is_terminal_event(&event) {
                    state.gate.finish(event);
                } else {
                    state.gate.emit(event);
                }
            }
        }
        IncomingMessage::Request { id, method, params } => match method.as_str() {
            // MCP tool calls ask for approval through MCP elicitation with an
            // approval marker; other elicitation forms are declined safely.
            "mcpServer/elicitation/request" => {
                if is_mcp_tool_approval(&params) {
                    let sequence = state.next_permission.fetch_add(1, Ordering::SeqCst) + 1;
                    let (event, pending) = mcp_approval_request(&id, &params, sequence);
                    if let AgentEvent::PermissionRequested {
                        id: permission_id, ..
                    } = &event
                    {
                        lock(&state.permissions).insert(permission_id.clone(), pending);
                    }
                    state.gate.emit(event);
                } else {
                    responder.respond(
                        id,
                        json!({"action": "decline", "content": null, "_meta": null}),
                    );
                }
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                let sequence = state.next_permission.fetch_add(1, Ordering::SeqCst) + 1;
                let (event, pending) = approval_request(&method, &id, &params, sequence);
                if let AgentEvent::PermissionRequested {
                    id: permission_id, ..
                } = &event
                {
                    lock(&state.permissions).insert(permission_id.clone(), pending);
                }
                state.gate.emit(event);
            }
            // Extra filesystem/network permissions are not granted; answering
            // with an empty grant keeps the turn moving (mirrors Orca).
            "item/permissions/requestApproval" => {
                responder.respond(
                    id,
                    json!({"permissions": {}, "scope": "turn", "strictAutoReview": true}),
                );
            }
            _ => {
                // Unsupported client methods (question tools, dynamic tools):
                // answer with a JSON-RPC error so the agent can move on.
                responder.respond_error(id, -32601, "method not supported");
            }
        },
    }
}

/// Translates one server notification into normalized events. Unknown
/// notifications yield nothing (the server emits many informational ones).
pub(super) fn translate_notification(
    method: &str,
    params: &Value,
    state: &CodexState,
) -> Vec<AgentEvent> {
    match method {
        "item/agentMessage/delta" => params
            .get("delta")
            .and_then(Value::as_str)
            .filter(|delta| !delta.is_empty())
            .map(|delta| {
                state.streamed_text.store(true, Ordering::SeqCst);
                vec![AgentEvent::TextDelta {
                    text: delta.to_string(),
                }]
            })
            .unwrap_or_default(),
        "item/started" => item_tool_started(params.get("item")).into_iter().collect(),
        "item/completed" => {
            let Some(item) = params.get("item") else {
                return Vec::new();
            };
            match item.get("type").and_then(Value::as_str) {
                Some("agentMessage") => {
                    let mut events = Vec::new();
                    if !state.streamed_text.swap(false, Ordering::SeqCst) {
                        if let Some(text) = item
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            events.push(AgentEvent::TextDelta {
                                text: text.to_string(),
                            });
                        }
                    }
                    events.push(AgentEvent::MessageCompleted);
                    events
                }
                Some(_) => item_tool_completed(item).into_iter().collect(),
                None => Vec::new(),
            }
        }
        "turn/completed" => match params.pointer("/turn/status").and_then(Value::as_str) {
            Some("completed") => vec![AgentEvent::TurnCompleted { usage: None }],
            Some("interrupted") => vec![AgentEvent::TurnStopped],
            Some("failed") => vec![AgentEvent::TurnFailed {
                code: "turnFailed".to_string(),
            }],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Maps tool item start notifications; other item types are ignored.
fn item_tool_started(item: Option<&Value>) -> Option<AgentEvent> {
    let item = item?;
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => Some(AgentEvent::ToolCallStarted {
            id,
            name: "command".to_string(),
            input: item
                .get("command")
                .map(compact_json)
                .unwrap_or_else(|| "{}".to_string()),
        }),
        "fileChange" => Some(AgentEvent::ToolCallStarted {
            id,
            name: "fileChange".to_string(),
            input: item
                .get("changes")
                .map(compact_json)
                .unwrap_or_else(|| "{}".to_string()),
        }),
        "mcpToolCall" => Some(AgentEvent::ToolCallStarted {
            id,
            name: item
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("mcpToolCall")
                .to_string(),
            input: item
                .get("arguments")
                .map(compact_json)
                .unwrap_or_else(|| "{}".to_string()),
        }),
        _ => None,
    }
}

/// Maps tool item completion notifications; other item types are ignored.
fn item_tool_completed(item: &Value) -> Option<AgentEvent> {
    let id = item.get("id").and_then(Value::as_str)?.to_string();
    let kind = item.get("type").and_then(Value::as_str)?;
    let status = item
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    let is_error = matches!(status, "failed" | "declined" | "cancelled");
    let output = match kind {
        "commandExecution" => item
            .get("aggregatedOutput")
            .or_else(|| item.get("aggregated_output"))
            .or_else(|| item.get("output"))
            .filter(|value| !value.is_null())
            .map(string_or_json),
        // MCP tool items carry `error: { message }` on failure and
        // `result: { content: [{ type: "text", text }] }` on success.
        "mcpToolCall" => item
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| content_text(item.pointer("/result/content")))
            .or_else(|| {
                item.get("error")
                    .filter(|value| !value.is_null())
                    .map(string_or_json)
            })
            .or_else(|| {
                item.get("result")
                    .filter(|value| !value.is_null())
                    .map(string_or_json)
            }),
        "fileChange" => item
            .get("output")
            .or_else(|| item.get("result"))
            .filter(|value| !value.is_null())
            .map(string_or_json),
        _ => return None,
    };
    Some(AgentEvent::ToolCallCompleted {
        id,
        output,
        is_error,
    })
}

fn string_or_json(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => compact_json(other),
    }
}

/// Extracts joined text from a string or an array of text blocks.
fn content_text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(items)) => {
            let parts: Vec<&str> = items
                .iter()
                .filter_map(|item| match item {
                    Value::String(text) => Some(text.as_str()),
                    other => other.get("text").and_then(Value::as_str),
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        _ => None,
    }
}

/// Builds the permission prompt for one server approval request.
fn approval_request(
    method: &str,
    request_id: &Value,
    params: &Value,
    sequence: u64,
) -> (AgentEvent, PendingApproval) {
    let permission_id = format!("codex-permission-{sequence}");
    let offered = params.get("availableDecisions").and_then(Value::as_array);
    let mut options: Vec<PermissionOption> = Vec::new();
    for (id, label) in APPROVAL_DECISIONS {
        let is_offered = match offered {
            Some(list) => list.iter().any(|value| value.as_str() == Some(id)),
            None => matches!(id, "accept" | "decline" | "cancel"),
        };
        if is_offered {
            options.push(PermissionOption {
                id: id.to_string(),
                label: label.to_string(),
            });
        }
    }
    if options.is_empty() {
        options.push(PermissionOption {
            id: "accept".to_string(),
            label: "Allow".to_string(),
        });
        options.push(PermissionOption {
            id: "decline".to_string(),
            label: "Decline".to_string(),
        });
    }
    let title = params
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match method {
            "item/commandExecution/requestApproval" => "Run command".to_string(),
            "item/fileChange/requestApproval" => "Apply file changes".to_string(),
            _ => "Approve request".to_string(),
        });
    let detail = match params.get("command") {
        Some(Value::String(command)) => command.clone(),
        Some(command) => compact_json(command),
        None => compact_json(params),
    };
    let event = AgentEvent::PermissionRequested {
        id: permission_id,
        title,
        detail: truncate_chars(detail, PERMISSION_DETAIL_MAX_CHARS),
        options,
    };
    (
        event,
        PendingApproval {
            request_id: request_id.clone(),
            reply: ApprovalReply::Decision,
        },
    )
}

/// Whether an MCP elicitation request is a tool-call approval (mirrors
/// Codex's own TUI check, adapted from Orca, MIT).
fn is_mcp_tool_approval(params: &Value) -> bool {
    if params
        .pointer("/_meta/codex_approval_kind")
        .and_then(Value::as_str)
        != Some("mcp_tool_call")
    {
        return false;
    }
    if let Some(mode) = params.get("mode").and_then(Value::as_str) {
        if mode != "form" {
            return false;
        }
    }
    match params.get("requestedSchema") {
        None | Some(Value::Null) => true,
        Some(schema) => {
            schema.get("type").and_then(Value::as_str) == Some("object")
                && schema
                    .get("properties")
                    .and_then(Value::as_object)
                    .is_some_and(|properties| properties.is_empty())
        }
    }
}

/// Decisions offered by one MCP tool-call approval; `acceptForSession` only
/// when the server allows persisting the grant for the session.
fn mcp_approval_decisions(params: &Value) -> Vec<&'static str> {
    let persists_session = match params.pointer("/_meta/persist") {
        Some(Value::Array(items)) => items.iter().any(|item| item.as_str() == Some("session")),
        Some(Value::String(value)) => value == "session",
        _ => false,
    };
    if persists_session {
        MCP_APPROVAL_DECISIONS.to_vec()
    } else {
        vec!["accept", "cancel"]
    }
}

/// Builds the permission prompt for one MCP tool-call approval request.
fn mcp_approval_request(
    request_id: &Value,
    params: &Value,
    sequence: u64,
) -> (AgentEvent, PendingApproval) {
    let permission_id = format!("codex-permission-{sequence}");
    let options: Vec<PermissionOption> = mcp_approval_decisions(params)
        .into_iter()
        .map(|decision| PermissionOption {
            id: decision.to_string(),
            label: APPROVAL_DECISIONS
                .iter()
                .find(|(id, _)| *id == decision)
                .map(|(_, label)| (*label).to_string())
                .unwrap_or_else(|| decision.to_string()),
        })
        .collect();
    let title = params
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "Approve this tool call?".to_string());
    let detail = params
        .pointer("/_meta/tool_params")
        .map(compact_json)
        .unwrap_or_else(|| compact_json(params));
    let event = AgentEvent::PermissionRequested {
        id: permission_id,
        title,
        detail: truncate_chars(detail, PERMISSION_DETAIL_MAX_CHARS),
        options,
    };
    (
        event,
        PendingApproval {
            request_id: request_id.clone(),
            reply: ApprovalReply::McpElicitation,
        },
    )
}

/// Builds the JSON-RPC result for one answered permission request. Returns
/// `None` when the option id is not valid for that request's protocol reply.
fn approval_response(reply: ApprovalReply, option_id: &str) -> Option<Value> {
    match reply {
        ApprovalReply::Decision => {
            approval_decision(option_id).map(|decision| json!({"decision": decision}))
        }
        ApprovalReply::McpElicitation => {
            mcp_approval_decision(option_id).map(mcp_elicitation_reply)
        }
    }
}

/// Maps an option id (including the shared deny id) to a Codex decision.
fn approval_decision(option_id: &str) -> Option<&'static str> {
    if option_id == PERMISSION_DENY_OPTION {
        return Some("decline");
    }
    APPROVAL_DECISIONS
        .iter()
        .find(|(id, _)| *id == option_id)
        .map(|(id, _)| *id)
}

/// Maps an option id (including the shared deny id) to an MCP approval decision.
fn mcp_approval_decision(option_id: &str) -> Option<&'static str> {
    if option_id == PERMISSION_DENY_OPTION || option_id == "decline" {
        return Some("cancel");
    }
    MCP_APPROVAL_DECISIONS
        .iter()
        .find(|decision| **decision == option_id)
        .copied()
}

/// The MCP elicitation result for one approval decision (mirrors Codex's TUI).
fn mcp_elicitation_reply(decision: &'static str) -> Value {
    match decision {
        "accept" => json!({"action": "accept", "content": null, "_meta": null}),
        "acceptForSession" => {
            json!({"action": "accept", "content": null, "_meta": {"persist": "session"}})
        }
        _ => json!({
            "action": "cancel",
            "content": null,
            "_meta": {"codex_approval_cancellation_reason": "user"},
        }),
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    /// Collects the events a state would push to the running turn.
    fn active_state() -> (Arc<CodexState>, mpsc::UnboundedReceiver<AgentEvent>) {
        let state = Arc::new(CodexState::new());
        let (tx, rx) = mpsc::unbounded_channel();
        let _end = state.gate.begin(tx);
        (state, rx)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        events
    }

    #[test]
    fn translates_notifications_into_turn_events() {
        let (state, mut rx) = active_state();

        for (method, params) in [
            (
                "item/agentMessage/delta",
                json!({"threadId": "t1", "turnId": "turn-1", "itemId": "msg-1", "delta": "Hel"}),
            ),
            (
                "item/agentMessage/delta",
                json!({"threadId": "t1", "turnId": "turn-1", "itemId": "msg-1", "delta": "lo"}),
            ),
            (
                "item/completed",
                json!({"threadId": "t1", "item": {"type": "agentMessage", "id": "msg-1", "text": "Hello"}}),
            ),
            (
                "item/started",
                json!({"threadId": "t1", "item": {"type": "commandExecution", "id": "cmd-1", "command": "ls -la", "cwd": "/tmp"}}),
            ),
            (
                "item/completed",
                json!({"threadId": "t1", "item": {"type": "commandExecution", "id": "cmd-1", "status": "completed", "aggregatedOutput": "a.txt\n", "exitCode": 0}}),
            ),
            (
                "item/completed",
                json!({"threadId": "t1", "item": {"type": "agentMessage", "id": "msg-2", "text": "All done"}}),
            ),
            // Informational notifications are ignored.
            (
                "turn/started",
                json!({"threadId": "t1", "turn": {"id": "turn-1"}}),
            ),
            (
                "thread/status/changed",
                json!({"threadId": "t1", "status": {"type": "active"}}),
            ),
            ("configWarning", json!({"message": "x"})),
            (
                "turn/completed",
                json!({"threadId": "t1", "turn": {"id": "turn-1", "status": "completed"}}),
            ),
        ] {
            for event in translate_notification(method, &params, &state) {
                if is_terminal_event(&event) {
                    state.gate.finish(event);
                } else {
                    state.gate.emit(event);
                }
            }
        }

        assert_eq!(
            drain(&mut rx),
            vec![
                AgentEvent::TextDelta {
                    text: "Hel".to_string()
                },
                AgentEvent::TextDelta {
                    text: "lo".to_string()
                },
                AgentEvent::MessageCompleted,
                AgentEvent::ToolCallStarted {
                    id: "cmd-1".to_string(),
                    name: "command".to_string(),
                    input: "\"ls -la\"".to_string(),
                },
                AgentEvent::ToolCallCompleted {
                    id: "cmd-1".to_string(),
                    output: Some("a.txt\n".to_string()),
                    is_error: false,
                },
                AgentEvent::TextDelta {
                    text: "All done".to_string()
                },
                AgentEvent::MessageCompleted,
                AgentEvent::TurnCompleted { usage: None },
            ]
        );
    }

    #[test]
    fn turn_failure_and_interrupt_map_to_terminal_events() {
        let (state, mut rx) = active_state();
        let failed = translate_notification(
            "turn/completed",
            &json!({"turn": {"id": "t", "status": "failed", "error": {"message": "x"}}}),
            &state,
        );
        assert_eq!(
            failed,
            vec![AgentEvent::TurnFailed {
                code: "turnFailed".to_string()
            }]
        );
        state.gate.finish(failed[0].clone());
        let interrupted = translate_notification(
            "turn/completed",
            &json!({"turn": {"id": "t", "status": "interrupted"}}),
            &state,
        );
        assert_eq!(interrupted, vec![AgentEvent::TurnStopped]);
        assert_eq!(
            drain(&mut rx),
            vec![AgentEvent::TurnFailed {
                code: "turnFailed".to_string()
            }]
        );
    }

    #[test]
    fn approval_request_maps_to_permission_and_decision_round_trip() {
        let (state, mut rx) = active_state();
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };

        handle_codex_message(
            &state,
            IncomingMessage::Request {
                id: json!(7),
                method: "item/commandExecution/requestApproval".to_string(),
                params: json!({
                    "threadId": "t1",
                    "itemId": "cmd-1",
                    "command": "rm -rf build",
                    "availableDecisions": ["accept", "acceptForSession", "decline"],
                }),
            },
            responder.clone(),
        );

        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        let AgentEvent::PermissionRequested {
            id,
            title,
            detail,
            options,
        } = &events[0]
        else {
            panic!("expected permission request, got {:?}", events[0]);
        };
        assert_eq!(id, "codex-permission-1");
        assert_eq!(title, "Run command");
        assert_eq!(detail, "rm -rf build");
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["accept", "acceptForSession", "decline"]
        );

        // The stored request id answers with the mapped decision.
        let pending = lock(&state.permissions)
            .remove(id)
            .expect("pending approval");
        let decision = approval_decision(PERMISSION_DENY_OPTION).unwrap();
        assert_eq!(decision, "decline");
        assert_eq!(approval_decision("accept"), Some("accept"));
        assert_eq!(
            approval_decision("acceptForSession"),
            Some("acceptForSession")
        );
        assert_eq!(approval_decision("bogus"), None);
        responder.respond(pending.request_id, json!({"decision": decision}));
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 7);
        assert_eq!(line["result"], json!({"decision": "decline"}));

        // Unsupported server requests get a JSON-RPC error instead of hanging.
        handle_codex_message(
            &state,
            IncomingMessage::Request {
                id: json!(8),
                method: "item/tool/requestUserInput".to_string(),
                params: json!({}),
            },
            responder,
        );
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 8);
        assert_eq!(line["error"]["code"], -32601);
    }

    #[test]
    fn approval_request_defaults_options_and_reason_title() {
        let (event, _pending) = approval_request(
            "item/fileChange/requestApproval",
            &json!(1),
            &json!({"reason": "Write generated files"}),
            2,
        );
        let AgentEvent::PermissionRequested {
            id, title, options, ..
        } = event
        else {
            panic!("expected permission request");
        };
        assert_eq!(id, "codex-permission-2");
        assert_eq!(title, "Write generated files");
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["accept", "decline", "cancel"]
        );
    }

    #[test]
    fn mcp_tool_approval_maps_to_permission_and_elicitation_replies() {
        let (state, mut rx) = active_state();
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };

        handle_codex_message(
            &state,
            IncomingMessage::Request {
                id: json!(11),
                method: "mcpServer/elicitation/request".to_string(),
                params: json!({
                    "threadId": "t1",
                    "turnId": "turn-1",
                    "serverName": "kiword-listen",
                    "message": "Allow tool list_meetings?",
                    "_meta": {
                        "codex_approval_kind": "mcp_tool_call",
                        "persist": "session",
                        "tool_params": {"limit": 10},
                    },
                }),
            },
            responder,
        );

        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        let AgentEvent::PermissionRequested {
            id,
            title,
            detail,
            options,
        } = &events[0]
        else {
            panic!("expected permission request, got {:?}", events[0]);
        };
        assert_eq!(id, "codex-permission-1");
        assert_eq!(title, "Allow tool list_meetings?");
        assert_eq!(detail, "{\"limit\":10}");
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["accept", "acceptForSession", "cancel"]
        );
        let pending = lock(&state.permissions)
            .remove(id)
            .expect("pending approval");
        assert_eq!(pending.reply, ApprovalReply::McpElicitation);

        assert_eq!(
            mcp_approval_decision(PERMISSION_DENY_OPTION),
            Some("cancel")
        );
        assert_eq!(mcp_approval_decision("decline"), Some("cancel"));
        assert_eq!(mcp_approval_decision("accept"), Some("accept"));
        assert_eq!(mcp_approval_decision("bogus"), None);

        assert_eq!(
            approval_response(ApprovalReply::McpElicitation, "accept"),
            Some(json!({"action": "accept", "content": null, "_meta": null}))
        );
        assert_eq!(
            approval_response(ApprovalReply::McpElicitation, "acceptForSession"),
            Some(json!({
                "action": "accept",
                "content": null,
                "_meta": {"persist": "session"},
            }))
        );
        assert_eq!(
            approval_response(ApprovalReply::McpElicitation, PERMISSION_DENY_OPTION),
            Some(json!({
                "action": "cancel",
                "content": null,
                "_meta": {"codex_approval_cancellation_reason": "user"},
            }))
        );
        assert_eq!(
            approval_response(ApprovalReply::Decision, PERMISSION_DENY_OPTION),
            Some(json!({"decision": "decline"}))
        );
        assert_eq!(approval_response(ApprovalReply::Decision, "bogus"), None);

        // Without a session grant only allow-once and cancel are offered.
        let (event, _pending) = mcp_approval_request(&json!(1), &json!({}), 2);
        let AgentEvent::PermissionRequested { options, .. } = event else {
            panic!("expected permission request");
        };
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["accept", "cancel"]
        );
    }

    #[test]
    fn unsupported_requests_and_forms_are_answered_safely() {
        let (state, mut rx) = active_state();
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };

        // An MCP form elicitation asks for structured input we cannot render.
        handle_codex_message(
            &state,
            IncomingMessage::Request {
                id: json!(12),
                method: "mcpServer/elicitation/request".to_string(),
                params: json!({
                    "message": "Fill this form",
                    "_meta": {"codex_approval_kind": "mcp_tool_call"},
                    "requestedSchema": {
                        "type": "object",
                        "properties": {"answer": {"type": "string"}},
                    },
                }),
            },
            responder.clone(),
        );
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 12);
        assert_eq!(
            line["result"],
            json!({"action": "decline", "content": null, "_meta": null})
        );
        assert!(drain(&mut rx).is_empty());

        // Extra permissions are answered with an empty grant, not a prompt.
        handle_codex_message(
            &state,
            IncomingMessage::Request {
                id: json!(13),
                method: "item/permissions/requestApproval".to_string(),
                params: json!({}),
            },
            responder,
        );
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 13);
        assert_eq!(
            line["result"],
            json!({"permissions": {}, "scope": "turn", "strictAutoReview": true})
        );
        assert!(drain(&mut rx).is_empty());
    }

    #[test]
    fn parses_model_list_pages_and_marks_default() {
        let page = json!({
            "data": [
                {
                    "id": "gpt-6-luna",
                    "model": "gpt-6-luna",
                    "displayName": "GPT-6-Luna",
                    "description": "Fast and affordable model for easier tasks.",
                    "hidden": false,
                    "isDefault": true,
                },
                {"id": "hidden-one", "model": "hidden-one", "displayName": "Hidden", "hidden": true},
                {
                    "id": "gpt-5.6-luna",
                    "model": "gpt-5.6-luna",
                    "displayName": "GPT-5.6-Luna",
                    "hidden": false,
                    "isDefault": false,
                },
            ],
            "nextCursor": "cursor-2",
        });
        let (models, next) = parse_model_page(&page);
        assert_eq!(next.as_deref(), Some("cursor-2"));
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-6-luna");
        assert_eq!(models[0].label, "GPT-6-Luna");
        assert_eq!(
            models[0].description.as_deref(),
            Some("Fast and affordable model for easier tasks.")
        );
        assert!(models[0].is_default);
        assert_eq!(models[1].id, "gpt-5.6-luna");
        assert!(!models[1].is_default);

        let mut undecided = models.clone();
        for model in &mut undecided {
            model.is_default = false;
        }
        mark_default_model(&mut undecided);
        assert!(undecided[0].is_default);
        assert!(!undecided[1].is_default);

        let (none, next) = parse_model_page(&json!({"data": [], "nextCursor": null}));
        assert!(none.is_empty());
        assert_eq!(next, None);
    }

    #[test]
    fn turn_permission_maps_modes_to_codex_policy() {
        let mut ask = json!({});
        apply_turn_permission(&mut ask, AgentPermissionMode::Ask);
        assert_eq!(
            ask,
            json!({
                "approvalPolicy": "on-request",
                "approvalsReviewer": "user",
                "sandboxPolicy": { "type": "readOnly" },
            })
        );

        // Codex has no edits-only mode: accept-edits falls back to ask.
        let mut edits = json!({});
        apply_turn_permission(&mut edits, AgentPermissionMode::AcceptEdits);
        assert_eq!(edits, ask);

        let mut auto = json!({});
        apply_turn_permission(&mut auto, AgentPermissionMode::Auto);
        assert_eq!(auto["approvalPolicy"], "on-request");
        assert_eq!(auto["approvalsReviewer"], "auto_review");
        assert_eq!(auto["sandboxPolicy"]["type"], "workspaceWrite");

        let mut full = json!({});
        apply_turn_permission(&mut full, AgentPermissionMode::FullAccess);
        assert_eq!(
            full,
            json!({
                "approvalPolicy": "never",
                "sandboxPolicy": { "type": "dangerFullAccess" },
            })
        );
    }

    #[test]
    fn mcp_tool_completion_prefers_error_message_and_result_text() {
        let failed = item_tool_completed(&json!({
            "type": "mcpToolCall",
            "id": "call-1",
            "status": "failed",
            "result": null,
            "error": {"message": "tool call was rejected"},
        }))
        .expect("completed event");
        assert_eq!(
            failed,
            AgentEvent::ToolCallCompleted {
                id: "call-1".to_string(),
                output: Some("tool call was rejected".to_string()),
                is_error: true,
            }
        );

        let succeeded = item_tool_completed(&json!({
            "type": "mcpToolCall",
            "id": "call-2",
            "status": "completed",
            "result": {
                "content": [{"type": "text", "text": "{\"meetings\": []}"}],
            },
        }))
        .expect("completed event");
        assert_eq!(
            succeeded,
            AgentEvent::ToolCallCompleted {
                id: "call-2".to_string(),
                output: Some("{\"meetings\": []}".to_string()),
                is_error: false,
            }
        );

        // A null result must not render as the string "null".
        let empty = item_tool_completed(&json!({
            "type": "mcpToolCall",
            "id": "call-3",
            "status": "completed",
            "result": null,
        }))
        .expect("completed event");
        assert_eq!(
            empty,
            AgentEvent::ToolCallCompleted {
                id: "call-3".to_string(),
                output: None,
                is_error: false,
            }
        );
    }

    #[test]
    fn closed_child_finishes_turn_as_failed_or_stopped() {
        let (state, mut rx) = active_state();
        let (outgoing, _outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };
        handle_codex_message(&state, IncomingMessage::Closed, responder.clone());
        assert_eq!(
            drain(&mut rx),
            vec![
                AgentEvent::ProcessExited { code: None },
                AgentEvent::TurnFailed {
                    code: "processExited".to_string()
                }
            ]
        );

        let (state, mut rx) = active_state();
        state.gate.cancel();
        handle_codex_message(&state, IncomingMessage::Closed, responder);
        assert_eq!(drain(&mut rx), vec![AgentEvent::TurnStopped]);
    }

    /// Manual smoke against the installed CLI; run with
    /// `cargo test listen::agent::adapters::codex::tests::manual_smoke -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "requires the installed codex CLI"]
    async fn manual_smoke_against_installed_codex() {
        let entry = crate::listen::agent::catalog::find("codex").expect("codex catalog entry");
        let adapter = Arc::new(CodexAdapter::new(entry));
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let request = TurnRequest {
            session_id: "smoke".to_string(),
            turn_id: "turn".to_string(),
            prompt: "Reply with exactly: pong".to_string(),
            cwd: dir.path().to_path_buf(),
            native_id: None,
            model: None,
            permission_mode: None,
        };
        let runner = Arc::clone(&adapter);
        let task = tokio::spawn(async move { runner.start_turn(request, tx).await });

        // The handshake (initialize + thread/start) must report a native id.
        let mut events = Vec::new();
        let native = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(event) = rx.recv().await {
                events.push(event.clone());
                if matches!(event, AgentEvent::SessionNativeId { .. }) {
                    return true;
                }
            }
            false
        })
        .await
        .expect("codex handshake timed out");
        assert!(native, "no native id: {events:?}");

        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = adapter.cancel_turn().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let _ = adapter.shutdown().await;
        while let Some(event) = rx.recv().await {
            let terminal = is_terminal_event(&event);
            events.push(event);
            if terminal {
                break;
            }
        }
        let result = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("turn task timed out")
            .expect("join");
        assert!(result.is_ok(), "start_turn failed: {result:?}");
        println!("codex smoke events: {events:?}");
    }

    #[test]
    fn correction_params_lock_down_the_turn() {
        // Task 3.3: the correction turn must run without approvals, tools,
        // plugins, network or chat history.
        let params = correction_turn_params("thread-1", "fix lines");
        assert_eq!(params.get("threadId"), Some(&json!("thread-1")));
        assert_eq!(
            params.get("input"),
            Some(&json!([{ "type": "text", "text": "fix lines" }]))
        );
        assert_eq!(params.get("approvalPolicy"), Some(&json!("never")));
        assert_eq!(
            params.get("sandboxPolicy"),
            Some(&json!({ "type": "readOnly", "networkAccess": false }))
        );
        assert_eq!(params.get("disabledPluginIds"), Some(&json!([])));
    }

    #[test]
    fn correction_answer_prefers_the_final_agent_message_item() {
        // Observed codex-cli 0.175.x shape: items live at the top level.
        let params = json!({
            "turn": { "id": "t1", "status": "completed" },
            "items": [
                { "type": "reasoning", "text": "thinking" },
                { "type": "agentMessage", "text": "{\"status\":\"corrected\"}" },
            ],
        });
        assert_eq!(
            correction_answer_text(&params),
            Some("{\"status\":\"corrected\"}".to_string())
        );

        // Embedded `turn.items` shape still resolves.
        let embedded = json!({
            "turn": {
                "status": "completed",
                "items": [{ "type": "agentMessage", "text": "answer" }],
            },
        });
        assert_eq!(correction_answer_text(&embedded), Some("answer".to_string()));

        // Empty or missing agent messages yield nothing so the delta
        // fallback gets a chance.
        let empty = json!({ "items": [{ "type": "agentMessage", "text": "" }] });
        assert_eq!(correction_answer_text(&empty), None);
        assert_eq!(correction_answer_text(&json!({})), None);
    }

    /// Manual smoke for the correction path; run with
    /// `cargo test listen::agent::adapters::codex::tests::manual_smoke_correction -- --ignored --nocapture`.
    /// Note (task 3.3d): the read-only sandbox does not remove the shell tool
    /// — a probe confirmed the model can still execute read-only commands.
    /// That is the strongest isolation Codex offers and is accepted by the
    /// spec (its story is sandboxing, not tool removal), so the prompt below
    /// stays a plain text exchange instead of inviting tool use.
    #[tokio::test]
    #[ignore = "requires the installed codex CLI"]
    async fn manual_smoke_correction_codex() {
        let entry = crate::listen::agent::catalog::find("codex").expect("codex catalog entry");
        let dir = tempfile::tempdir().unwrap();
        // A plain reply keeps the smoke about the protocol round-trip, not
        // about sandbox behavior.
        let prompt = "Reply with the single word: pong";
        let answer = tokio::time::timeout(
            Duration::from_secs(90),
            run_correction(&entry, prompt, dir.path()),
        )
        .await
        .expect("correction smoke timed out")
        .expect("correction turn failed");
        println!("codex correction answer: {answer}");
        assert!(answer.contains("pong"), "unexpected answer: {answer}");
    }
}
