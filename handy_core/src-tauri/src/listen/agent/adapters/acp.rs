//! Generic ACP (Agent Client Protocol) adapter (design D3).
//!
//! One long-lived child per session, NDJSON JSON-RPC over stdio:
//! `initialize` → `session/new` (or `session/load` / `session/resume` when the
//! agent advertises it) → `session/prompt`; `session/update` notifications
//! stream chunks and tool calls, `session/request_permission` server requests
//! map to `PermissionRequested`, and `session/cancel` asks the agent to stop
//! the turn. Unknown frames and unknown update kinds are ignored.
//!
//! None of the first-release ACP agents (Gemini CLI, OpenCode, Qwen Code) is
//! installed on the development machine, so the frames here follow the
//! protocol schema and are covered by fixture tests only.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use super::{
    build_command, compact_json, lock, truncate_chars, IncomingMessage, JsonRpcConnection,
    RpcMessageHandler, RpcResponder, TurnGate,
};
use crate::listen::agent::catalog::{AgentCatalogEntry, AgentPermissionMode};
use crate::listen::agent::event::{
    AdapterError, AgentAdapter, AgentEvent, PermissionOption, TurnRequest, PERMISSION_DENY_OPTION,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PERMISSION_DETAIL_MAX_CHARS: usize = 2000;

/// One permission option the agent offered.
struct AcpOption {
    id: String,
    kind: String,
}

struct PendingPermission {
    request_id: Value,
    options: Vec<AcpOption>,
}

struct AcpState {
    gate: TurnGate,
    permissions: Mutex<HashMap<String, PendingPermission>>,
    next_permission: AtomicU64,
    session_id: Mutex<Option<String>>,
    /// `session/load` replays history through `session/update`; those updates
    /// do not belong to the active turn and are ignored.
    loading: AtomicBool,
    /// Full access answers permission requests with an allow option instead
    /// of asking the user, mirroring Orca's ACP full-access behavior.
    auto_approve: AtomicBool,
}

impl AcpState {
    fn new() -> Self {
        Self {
            gate: TurnGate::new(),
            permissions: Mutex::new(HashMap::new()),
            next_permission: AtomicU64::new(0),
            session_id: Mutex::new(None),
            loading: AtomicBool::new(false),
            auto_approve: AtomicBool::new(false),
        }
    }
}

struct ConnectedAcp {
    rpc: Arc<JsonRpcConnection>,
    initialized: Value,
}

pub struct AcpAdapter {
    entry: AgentCatalogEntry,
    state: Arc<AcpState>,
    connection: tokio::sync::Mutex<Option<ConnectedAcp>>,
}

impl AcpAdapter {
    pub fn new(entry: AgentCatalogEntry) -> Self {
        Self {
            entry,
            state: Arc::new(AcpState::new()),
            connection: tokio::sync::Mutex::new(None),
        }
    }

    /// Returns the warm initialized connection, spawning and handshaking one
    /// when absent or closed.
    async fn ensure_connection(
        &self,
        cwd: &Path,
    ) -> Result<(Arc<JsonRpcConnection>, Value), AdapterError> {
        let mut guard = self.connection.lock().await;
        if let Some(connected) = guard.as_ref() {
            if !connected.rpc.is_closed() {
                return Ok((Arc::clone(&connected.rpc), connected.initialized.clone()));
            }
        }
        *guard = None;

        let mut command = build_command(&self.entry, &[])?;
        command.current_dir(cwd);
        let state = Arc::clone(&self.state);
        let handler: RpcMessageHandler = Arc::new(move |message, responder| {
            handle_acp_message(&state, message, responder);
        });
        let rpc = JsonRpcConnection::spawn(command, handler)?;

        let initialized = match tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            rpc.request("initialize", initialize_params()),
        )
        .await
        {
            Ok(Ok(value)) => value,
            _ => {
                rpc.shutdown().await;
                return Err(AdapterError::Protocol);
            }
        };
        *guard = Some(ConnectedAcp {
            rpc: Arc::clone(&rpc),
            initialized: initialized.clone(),
        });
        Ok((rpc, initialized))
    }

    /// Binds the conversation's session: loads the stored session when the
    /// agent advertises it, otherwise opens a fresh session and reports its
    /// id as the native handle.
    async fn ensure_session(
        &self,
        rpc: &JsonRpcConnection,
        initialized: &Value,
        request: &TurnRequest,
    ) -> Result<String, AdapterError> {
        let cwd = request.cwd.to_string_lossy().to_string();
        if let Some(native_id) = &request.native_id {
            if let Some(method) = resume_method(initialized) {
                self.state.loading.store(true, Ordering::SeqCst);
                let loaded = tokio::time::timeout(
                    REQUEST_TIMEOUT,
                    rpc.request(
                        method,
                        json!({"cwd": cwd, "mcpServers": [], "sessionId": native_id}),
                    ),
                )
                .await;
                self.state.loading.store(false, Ordering::SeqCst);
                if matches!(loaded, Ok(Ok(_))) {
                    return Ok(native_id.clone());
                }
                // A failed load falls through to a fresh session.
            }
        }
        let value = tokio::time::timeout(
            REQUEST_TIMEOUT,
            rpc.request("session/new", json!({"cwd": cwd, "mcpServers": []})),
        )
        .await
        .map_err(|_| AdapterError::Protocol)?
        .map_err(|_| AdapterError::Protocol)?;
        let session_id = value
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(AdapterError::Protocol)?
            .to_string();
        self.state.gate.emit(AgentEvent::SessionNativeId {
            native_id: session_id.clone(),
        });
        Ok(session_id)
    }

    /// Answers leftover permission requests with a reject/cancel outcome so
    /// the agent is not left waiting after the turn ends.
    fn cancel_pending_permissions(&self, rpc: &JsonRpcConnection) {
        let pending: Vec<PendingPermission> = lock(&self.state.permissions)
            .drain()
            .map(|(_, permission)| permission)
            .collect();
        for permission in pending {
            let result = match reject_option(&permission.options) {
                Some(option_id) => selected_outcome(&option_id),
                None => cancelled_outcome(),
            };
            rpc.respond(permission.request_id, result);
        }
    }
}

#[async_trait]
impl AgentAdapter for AcpAdapter {
    async fn start_turn(
        &self,
        request: TurnRequest,
        events: UnboundedSender<AgentEvent>,
    ) -> Result<(), AdapterError> {
        let _end_rx = self.state.gate.begin(events);
        *lock(&self.state.session_id) = None;
        lock(&self.state.permissions).clear();
        self.state.auto_approve.store(
            request.permission_mode == Some(AgentPermissionMode::FullAccess),
            Ordering::SeqCst,
        );

        let result: Result<(), AdapterError> = async {
            let (rpc, initialized) = self.ensure_connection(&request.cwd).await?;
            let session_id = self.ensure_session(&rpc, &initialized, &request).await?;
            *lock(&self.state.session_id) = Some(session_id.clone());

            let response = rpc
                .request(
                    "session/prompt",
                    json!({
                        "sessionId": session_id,
                        "prompt": [{"type": "text", "text": request.prompt}],
                    }),
                )
                .await
                .map_err(|_| AdapterError::Protocol)?;
            self.cancel_pending_permissions(&rpc);
            let stop = response
                .get("stopReason")
                .and_then(Value::as_str)
                .unwrap_or("end_turn");
            let event = match stop {
                "cancelled" => AgentEvent::TurnStopped,
                "end_turn" | "max_tokens" | "max_turn_requests" => {
                    AgentEvent::TurnCompleted { usage: None }
                }
                _ => AgentEvent::TurnFailed {
                    code: "turnFailed".to_string(),
                },
            };
            self.state.gate.finish(event);
            Ok(())
        }
        .await;

        self.state.gate.clear();
        *lock(&self.state.session_id) = None;
        lock(&self.state.permissions).clear();
        self.state.auto_approve.store(false, Ordering::SeqCst);
        result
    }

    async fn cancel_turn(&self) -> Result<(), AdapterError> {
        if !self.state.gate.has_active() {
            return Err(AdapterError::NotRunning);
        }
        let Some(session_id) = lock(&self.state.session_id).clone() else {
            return Err(AdapterError::NotRunning);
        };
        let Some(rpc) = self
            .connection
            .lock()
            .await
            .as_ref()
            .map(|connected| Arc::clone(&connected.rpc))
        else {
            return Err(AdapterError::NotRunning);
        };
        self.state.gate.cancel();
        rpc.notify("session/cancel", json!({"sessionId": session_id}));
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
        let Some(selection) = select_option(&pending.options, option_id) else {
            lock(&self.state.permissions).insert(permission_id.to_string(), pending);
            return Err(AdapterError::Protocol);
        };
        let result = match selection {
            Some(option_id) => selected_outcome(&option_id),
            None => cancelled_outcome(),
        };
        let Some(rpc) = self
            .connection
            .lock()
            .await
            .as_ref()
            .map(|connected| Arc::clone(&connected.rpc))
        else {
            return Err(AdapterError::Protocol);
        };
        rpc.respond(pending.request_id, result);
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), AdapterError> {
        let connected = self.connection.lock().await.take();
        if let Some(connected) = connected {
            connected.rpc.shutdown().await;
        }
        Ok(())
    }
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": {"readTextFile": false, "writeTextFile": false},
            "terminal": false,
        },
        "clientInfo": {
            "name": "kiword-listen",
            "title": "Listen",
            "version": env!("CARGO_PKG_VERSION"),
        },
    })
}

/// Which load method the agent advertises for binding an existing session.
fn resume_method(initialized: &Value) -> Option<&'static str> {
    let capabilities = initialized.get("agentCapabilities");
    let can_load = capabilities
        .and_then(|caps| caps.get("loadSession"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if can_load {
        return Some("session/load");
    }
    let can_resume = capabilities
        .and_then(|caps| caps.pointer("/sessionCapabilities/resume"))
        .is_some_and(|resume| !resume.is_null());
    if can_resume {
        Some("session/resume")
    } else {
        None
    }
}

/// Maps one inbound ACP message onto the turn's events and responses.
fn handle_acp_message(state: &AcpState, message: IncomingMessage, responder: RpcResponder) {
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
            if method != "session/update" || state.loading.load(Ordering::SeqCst) {
                return;
            }
            let active = lock(&state.session_id).clone();
            if let (Some(active), Some(incoming)) = (
                active.as_deref(),
                params.get("sessionId").and_then(Value::as_str),
            ) {
                if active != incoming {
                    return;
                }
            }
            if let Some(update) = params.get("update") {
                for event in translate_update(update) {
                    state.gate.emit(event);
                }
            }
        }
        IncomingMessage::Request { id, method, params } => {
            if method != "session/request_permission" {
                responder.respond_error(id, -32601, "method not supported");
                return;
            }
            if state.auto_approve.load(Ordering::SeqCst) {
                if let Some(option_id) = allow_option(&params) {
                    responder.respond(id, selected_outcome(&option_id));
                    return;
                }
            }
            let sequence = state.next_permission.fetch_add(1, Ordering::SeqCst) + 1;
            let permission_id = format!("acp-permission-{sequence}");
            match build_permission_request(&id, &params, &permission_id) {
                Some((event, pending)) => {
                    lock(&state.permissions).insert(permission_id, pending);
                    state.gate.emit(event);
                }
                // Without options there is nothing to ask; decline politely.
                None => responder.respond(id, cancelled_outcome()),
            }
        }
    }
}

/// Translates one `session/update` payload into normalized events. Updates
/// that are not rendered (thoughts, plans, mode changes, ...) yield nothing.
pub(super) fn translate_update(update: &Value) -> Vec<AgentEvent> {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            let content = update.get("content");
            if content
                .and_then(|content| content.get("type"))
                .and_then(Value::as_str)
                == Some("text")
            {
                if let Some(text) = content
                    .and_then(|content| content.get("text"))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                {
                    return vec![AgentEvent::TextDelta {
                        text: text.to_string(),
                    }];
                }
            }
            Vec::new()
        }
        "tool_call" => {
            let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            let name = update
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.is_empty())
                .or_else(|| update.get("kind").and_then(Value::as_str))
                .unwrap_or("tool");
            let input = update
                .get("rawInput")
                .map(compact_json)
                .unwrap_or_else(|| "{}".to_string());
            vec![AgentEvent::ToolCallStarted {
                id: id.to_string(),
                name: name.to_string(),
                input,
            }]
        }
        "tool_call_update" => {
            let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            let status = update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_error = status == "failed";
            if status != "completed" && !is_error {
                return Vec::new();
            }
            let output = update
                .get("rawOutput")
                .map(|value| match value {
                    Value::String(text) => text.clone(),
                    other => compact_json(other),
                })
                .or_else(|| content_text(update.get("content")));
            vec![AgentEvent::ToolCallCompleted {
                id: id.to_string(),
                output,
                is_error,
            }]
        }
        _ => Vec::new(),
    }
}

/// Extracts text from a tool-call content array.
fn content_text(content: Option<&Value>) -> Option<String> {
    let items = content?.as_array()?;
    let mut parts = Vec::new();
    for item in items {
        if let Some(text) = item.pointer("/content/text").and_then(Value::as_str) {
            parts.push(text);
        } else if let Some(text) = item.get("text").and_then(Value::as_str) {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Builds the permission prompt for one `session/request_permission` request.
/// Returns `None` when the agent offered no options.
fn build_permission_request(
    request_id: &Value,
    params: &Value,
    permission_id: &str,
) -> Option<(AgentEvent, PendingPermission)> {
    let options: Vec<PermissionOption> = params
        .get("options")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|option| {
            let id = option.get("optionId").and_then(Value::as_str)?;
            let name = option.get("name").and_then(Value::as_str).unwrap_or(id);
            Some(PermissionOption {
                id: id.to_string(),
                label: name.to_string(),
            })
        })
        .collect();
    if options.is_empty() {
        return None;
    }
    let acp_options: Vec<AcpOption> = params
        .get("options")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|option| {
            let id = option.get("optionId").and_then(Value::as_str)?;
            let kind = option
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(AcpOption {
                id: id.to_string(),
                kind: kind.to_string(),
            })
        })
        .collect();
    let tool_call = params.get("toolCall");
    let title = tool_call
        .and_then(|call| call.get("title"))
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .unwrap_or("Permission request")
        .to_string();
    let detail = tool_call
        .map(compact_json)
        .unwrap_or_else(|| compact_json(params));
    let event = AgentEvent::PermissionRequested {
        id: permission_id.to_string(),
        title,
        detail: truncate_chars(detail, PERMISSION_DETAIL_MAX_CHARS),
        options,
    };
    Some((
        event,
        PendingPermission {
            request_id: request_id.clone(),
            options: acp_options,
        },
    ))
}

/// Resolves a user's option id against the offered options: returns
/// `Some(Some(id))` for a selected option, `Some(None)` for a cancel outcome,
/// and `None` when the option is unknown.
fn select_option(options: &[AcpOption], option_id: &str) -> Option<Option<String>> {
    if option_id == PERMISSION_DENY_OPTION {
        return Some(reject_option(options));
    }
    if options.iter().any(|option| option.id == option_id) {
        Some(Some(option_id.to_string()))
    } else {
        None
    }
}

fn reject_option(options: &[AcpOption]) -> Option<String> {
    options
        .iter()
        .find(|option| option.kind.starts_with("reject"))
        .map(|option| option.id.clone())
}

/// Picks the broadest allow option for Full access auto-approval, preferring
/// `allow_always` so repeated requests stay silent.
fn allow_option(params: &Value) -> Option<String> {
    params
        .get("options")?
        .as_array()?
        .iter()
        .filter_map(|option| {
            let id = option.get("optionId").and_then(Value::as_str)?;
            let kind = option
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !kind.starts_with("allow") {
                return None;
            }
            let rank = match kind {
                "allow_always" => 2,
                "allow_once" => 1,
                _ => 0,
            };
            Some((rank, id))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id.to_string())
}

fn selected_outcome(option_id: &str) -> Value {
    json!({"outcome": {"outcome": "selected", "optionId": option_id}})
}

fn cancelled_outcome() -> Value {
    json!({"outcome": {"outcome": "cancelled"}})
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    fn active_state() -> (Arc<AcpState>, mpsc::UnboundedReceiver<AgentEvent>) {
        let state = Arc::new(AcpState::new());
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

    fn permission_params() -> Value {
        json!({
            "sessionId": "acp-1",
            "toolCall": {
                "toolCallId": "tool-1",
                "title": "Run `ls`",
                "kind": "execute",
                "status": "pending",
            },
            "options": [
                {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "allow-always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"},
            ],
        })
    }

    #[test]
    fn translates_message_and_tool_updates() {
        assert_eq!(
            translate_update(&json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "Hel"}
            })),
            vec![AgentEvent::TextDelta {
                text: "Hel".to_string()
            }]
        );
        // Non-text chunks and unrendered update kinds are ignored.
        assert!(translate_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "image", "data": "..."}
        }))
        .is_empty());
        assert!(translate_update(&json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "thinking"}
        }))
        .is_empty());
        assert!(
            translate_update(&json!({"sessionUpdate": "available_commands_update"})).is_empty()
        );

        assert_eq!(
            translate_update(&json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "tool-1",
                "title": "Run `ls`",
                "kind": "execute",
                "status": "pending",
                "rawInput": {"command": "ls"}
            })),
            vec![AgentEvent::ToolCallStarted {
                id: "tool-1".to_string(),
                name: "Run `ls`".to_string(),
                input: "{\"command\":\"ls\"}".to_string(),
            }]
        );
        // Pending/in-progress updates are not completions.
        assert!(translate_update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tool-1",
            "status": "in_progress"
        }))
        .is_empty());
        assert_eq!(
            translate_update(&json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "completed",
                "content": [
                    {"type": "content", "content": {"type": "text", "text": "a.txt"}}
                ]
            })),
            vec![AgentEvent::ToolCallCompleted {
                id: "tool-1".to_string(),
                output: Some("a.txt".to_string()),
                is_error: false,
            }]
        );
        assert_eq!(
            translate_update(&json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tool-1",
                "status": "failed",
                "rawOutput": "permission denied"
            })),
            vec![AgentEvent::ToolCallCompleted {
                id: "tool-1".to_string(),
                output: Some("permission denied".to_string()),
                is_error: true,
            }]
        );
    }

    #[test]
    fn permission_request_round_trips_options_and_deny() {
        let (state, mut rx) = active_state();
        *lock(&state.session_id) = Some("acp-1".to_string());
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };

        handle_acp_message(
            &state,
            IncomingMessage::Request {
                id: json!(5),
                method: "session/request_permission".to_string(),
                params: permission_params(),
            },
            responder.clone(),
        );

        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        let AgentEvent::PermissionRequested {
            id, title, options, ..
        } = &events[0]
        else {
            panic!("expected permission request, got {:?}", events[0]);
        };
        assert_eq!(id, "acp-permission-1");
        assert_eq!(title, "Run `ls`");
        assert_eq!(
            options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["allow-once", "allow-always", "reject-once"]
        );

        let pending = lock(&state.permissions)
            .remove(id)
            .expect("pending permission");
        // The shared deny id maps to the protocol's reject option.
        assert_eq!(
            select_option(&pending.options, PERMISSION_DENY_OPTION),
            Some(Some("reject-once".to_string()))
        );
        assert_eq!(
            select_option(&pending.options, "allow-once"),
            Some(Some("allow-once".to_string()))
        );
        assert_eq!(select_option(&pending.options, "bogus"), None);

        responder.respond(pending.request_id, selected_outcome("reject-once"));
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 5);
        assert_eq!(
            line["result"],
            json!({"outcome": {"outcome": "selected", "optionId": "reject-once"}})
        );

        // Unsupported server requests are answered with an error.
        handle_acp_message(
            &state,
            IncomingMessage::Request {
                id: json!(6),
                method: "fs/read_text_file".to_string(),
                params: json!({}),
            },
            responder,
        );
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 6);
        assert_eq!(line["error"]["code"], -32601);
    }

    #[test]
    fn session_updates_ignore_replay_and_foreign_sessions() {
        let (state, mut rx) = active_state();
        *lock(&state.session_id) = Some("acp-1".to_string());
        let (outgoing, _outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };
        let chunk = json!({
            "sessionId": "acp-1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}}
        });

        // During session/load replay, updates are history, not turn output.
        state.loading.store(true, Ordering::SeqCst);
        handle_acp_message(
            &state,
            IncomingMessage::Notification {
                method: "session/update".to_string(),
                params: chunk.clone(),
            },
            responder.clone(),
        );
        state.loading.store(false, Ordering::SeqCst);
        assert!(drain(&mut rx).is_empty());

        // Updates for another session are ignored.
        handle_acp_message(
            &state,
            IncomingMessage::Notification {
                method: "session/update".to_string(),
                params: json!({
                    "sessionId": "other",
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "no"}}
                }),
            },
            responder.clone(),
        );
        assert!(drain(&mut rx).is_empty());

        handle_acp_message(
            &state,
            IncomingMessage::Notification {
                method: "session/update".to_string(),
                params: chunk,
            },
            responder,
        );
        assert_eq!(
            drain(&mut rx),
            vec![AgentEvent::TextDelta {
                text: "hi".to_string()
            }]
        );
    }

    #[test]
    fn resume_method_gates_on_advertised_capabilities() {
        assert_eq!(
            resume_method(&json!({"agentCapabilities": {"loadSession": true}})),
            Some("session/load")
        );
        assert_eq!(
            resume_method(&json!({"agentCapabilities": {"sessionCapabilities": {"resume": {}}}})),
            Some("session/resume")
        );
        assert_eq!(
            resume_method(&json!({"agentCapabilities": {"loadSession": false}})),
            None
        );
        assert_eq!(resume_method(&json!({})), None);
    }

    #[test]
    fn closed_child_finishes_turn_as_failed_or_stopped() {
        let (state, mut rx) = active_state();
        let (outgoing, _outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };
        handle_acp_message(&state, IncomingMessage::Closed, responder.clone());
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
        handle_acp_message(&state, IncomingMessage::Closed, responder);
        assert_eq!(drain(&mut rx), vec![AgentEvent::TurnStopped]);
    }

    #[test]
    fn full_access_auto_approves_permission_requests() {
        let (state, mut rx) = active_state();
        state.auto_approve.store(true, Ordering::SeqCst);
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };
        handle_acp_message(
            &state,
            IncomingMessage::Request {
                id: json!(11),
                method: "session/request_permission".to_string(),
                params: permission_params(),
            },
            responder.clone(),
        );
        // No card is surfaced; the broadest allow option is answered directly.
        assert!(drain(&mut rx).is_empty());
        assert!(lock(&state.permissions).is_empty());
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 11);
        assert_eq!(line["result"], selected_outcome("allow-always"));

        // Without an allow option the request still goes to the user.
        state.auto_approve.store(false, Ordering::SeqCst);
        handle_acp_message(
            &state,
            IncomingMessage::Request {
                id: json!(12),
                method: "session/request_permission".to_string(),
                params: json!({
                    "sessionId": "acp-1",
                    "toolCall": {"title": "Run"},
                    "options": [{"optionId": "reject-only", "name": "Reject", "kind": "reject_once"}],
                }),
            },
            responder,
        );
        let events = drain(&mut rx);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], AgentEvent::PermissionRequested { .. }));
    }

    #[test]
    fn permission_without_options_is_declined_immediately() {
        let (state, mut rx) = active_state();
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel();
        let responder = RpcResponder { outgoing };
        handle_acp_message(
            &state,
            IncomingMessage::Request {
                id: json!(9),
                method: "session/request_permission".to_string(),
                params: json!({"sessionId": "acp-1", "options": []}),
            },
            responder,
        );
        assert!(drain(&mut rx).is_empty());
        let line: Value = serde_json::from_str(&outgoing_rx.try_recv().unwrap()).unwrap();
        assert_eq!(line["id"], 9);
        assert_eq!(line["result"], cancelled_outcome());
    }
}
