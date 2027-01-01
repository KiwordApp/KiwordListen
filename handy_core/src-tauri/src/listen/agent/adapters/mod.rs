//! Protocol adapters for agent chat (design D3/D4).
//!
//! Each adapter launches its protocol child, translates its frames into
//! [`AgentEvent`], and supports protocol cancellation. The shared pieces here
//! are the catalog-driven command builder, a line-framed JSON-RPC connection
//! for the long-lived Codex and ACP children, and the transport router the
//! session manager receives as its [`AdapterFactory`].

pub mod acp;
pub mod claude;
pub mod codex;

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use super::catalog::{AgentCatalogEntry, AgentModelOption, AgentTransport};
use super::event::{AdapterError, AgentAdapter, AgentEvent};
use super::manager::AdapterFactory;
use crate::listen::claude_connect::resolve_cli;

/// Spawns helper processes without flashing a console window.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Routing factory handed to the session manager: picks the adapter for the
/// catalog entry's transport.
pub struct TransportAdapterFactory;

impl AdapterFactory for TransportAdapterFactory {
    fn create(&self, entry: &AgentCatalogEntry) -> Result<Arc<dyn AgentAdapter>, AdapterError> {
        create_adapter(entry)
    }
}

/// Builds the adapter matching `entry.transport`.
pub fn create_adapter(entry: &AgentCatalogEntry) -> Result<Arc<dyn AgentAdapter>, AdapterError> {
    match entry.transport {
        AgentTransport::ClaudeSdk => Ok(Arc::new(claude::ClaudeAdapter::new(entry.clone()))),
        AgentTransport::CodexAppServer => Ok(Arc::new(codex::CodexAdapter::new(entry.clone()))),
        AgentTransport::Acp => Ok(Arc::new(acp::AcpAdapter::new(entry.clone()))),
    }
}

/// Lists the selectable models for an installed agent. ACP agents advertise
/// their models only after a session exists, so the first release keeps their
/// CLI default (empty list).
pub async fn list_models(entry: &AgentCatalogEntry) -> Result<Vec<AgentModelOption>, AdapterError> {
    match entry.transport {
        AgentTransport::ClaudeSdk => Ok(claude::list_models()),
        AgentTransport::CodexAppServer => codex::list_models(entry).await,
        AgentTransport::Acp => Ok(Vec::new()),
    }
}

/// Runs one isolated correction turn (task 3.3) through the entry's
/// transport. ACP agents are outside the first correction release.
pub(in crate::listen) async fn run_correction_once(
    entry: &AgentCatalogEntry,
    prompt: &str,
    cwd: &std::path::Path,
) -> Result<String, AdapterError> {
    match entry.transport {
        AgentTransport::ClaudeSdk => claude::run_correction(entry, prompt, cwd).await,
        AgentTransport::CodexAppServer => codex::run_correction(entry, prompt, cwd).await,
        AgentTransport::Acp => Err(AdapterError::Unavailable),
    }
}

/// Builds a protocol child command from a catalog launch spec. Extra args come
/// after the catalog args; prompts never go on argv (design D10).
pub(super) fn build_command(
    entry: &AgentCatalogEntry,
    extra_args: &[&str],
) -> Result<Command, AdapterError> {
    let cli = resolve_cli(&entry.launch.command).ok_or(AdapterError::Unavailable)?;
    let mut command = Command::new(cli);
    command.args(&entry.launch.args);
    command.args(extra_args);
    for env in &entry.launch.env {
        command.env(&env.key, &env.value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

/// Compact JSON text for tool inputs and outputs stored in message blocks.
pub(super) fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

/// Truncates long protocol detail strings shown in permission cards.
pub(super) fn truncate_chars(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    let mut truncated: String = text.chars().take(max_chars).collect();
    truncated.push('…');
    truncated
}

/// Whether an event ends the turn.
pub(super) fn is_terminal_event(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::TurnCompleted { .. } | AgentEvent::TurnFailed { .. } | AgentEvent::TurnStopped
    )
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Per-turn event channel and terminal-event guard shared by the long-lived
/// (Codex / ACP) adapters. `finish` emits the terminal event at most once and
/// wakes the turn task waiting on a protocol notification.
pub(super) struct TurnGate {
    events: Mutex<Option<mpsc::UnboundedSender<AgentEvent>>>,
    end: Mutex<Option<oneshot::Sender<()>>>,
    terminal_sent: AtomicBool,
    cancelled: AtomicBool,
}

impl TurnGate {
    pub(super) fn new() -> Self {
        Self {
            events: Mutex::new(None),
            end: Mutex::new(None),
            terminal_sent: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
        }
    }

    /// Starts a turn; the returned receiver resolves when the turn ends.
    pub(super) fn begin(&self, events: mpsc::UnboundedSender<AgentEvent>) -> oneshot::Receiver<()> {
        self.terminal_sent.store(false, Ordering::SeqCst);
        self.cancelled.store(false, Ordering::SeqCst);
        *lock(&self.events) = Some(events);
        let (tx, rx) = oneshot::channel();
        *lock(&self.end) = Some(tx);
        rx
    }

    pub(super) fn has_active(&self) -> bool {
        lock(&self.events).is_some()
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Marks the active turn as user-cancelled before asking the protocol.
    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub(super) fn emit(&self, event: AgentEvent) {
        if let Some(events) = lock(&self.events).as_ref() {
            let _ = events.send(event);
        }
    }

    /// Emits the terminal event at most once and signals the turn task.
    pub(super) fn finish(&self, event: AgentEvent) {
        if self.terminal_sent.swap(true, Ordering::SeqCst) {
            return;
        }
        self.emit(event);
        if let Some(end) = lock(&self.end).take() {
            let _ = end.send(());
        }
    }

    /// Clears the turn state once the adapter's turn future resolved.
    pub(super) fn clear(&self) {
        *lock(&self.events) = None;
        *lock(&self.end) = None;
    }
}

/// One inbound JSON-RPC message from a protocol child.
pub(super) enum IncomingMessage {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// The child's stdout closed; the process exited or was killed.
    Closed,
}

pub(super) type RpcMessageHandler = Arc<dyn Fn(IncomingMessage, RpcResponder) + Send + Sync>;

/// Writes JSON-RPC responses back to the child.
#[derive(Clone)]
pub(super) struct RpcResponder {
    outgoing: mpsc::UnboundedSender<String>,
}

impl RpcResponder {
    pub(super) fn respond(&self, id: Value, result: Value) {
        let line = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
        let _ = self.outgoing.send(line);
    }

    pub(super) fn respond_error(&self, id: Value, code: i64, message: &str) {
        let line = json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            .to_string();
        let _ = self.outgoing.send(line);
    }
}

/// Failure categories of one JSON-RPC call.
#[derive(Debug, Clone)]
pub(super) enum RpcError {
    /// The child closed before answering.
    Closed,
    /// The peer answered with a JSON-RPC error object.
    Remote(Value),
}

/// Line-framed JSON-RPC over a child's stdio (Codex app-server and ACP).
pub(super) struct JsonRpcConnection {
    outgoing: mpsc::UnboundedSender<String>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>,
    next_id: AtomicU64,
    child: AsyncMutex<Child>,
    closed: Arc<AtomicBool>,
}

impl JsonRpcConnection {
    /// Spawns the prepared command (stdin/stdout pipes already configured) and
    /// starts the writer and reader tasks. `handler` receives notifications,
    /// server requests, and the final `Closed` message.
    pub(super) fn spawn(
        mut command: Command,
        handler: RpcMessageHandler,
    ) -> Result<Arc<Self>, AdapterError> {
        let mut child = command.spawn().map_err(|_| AdapterError::SpawnFailed)?;
        let stdin = child.stdin.take().ok_or(AdapterError::SpawnFailed)?;
        let stdout = child.stdout.take().ok_or(AdapterError::SpawnFailed)?;

        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel::<String>();
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));

        // Writer task: serializes all outgoing lines onto the child's stdin.
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = outgoing_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let reader_pending = Arc::clone(&pending);
        let reader_closed = Arc::clone(&closed);
        let reader_outgoing = outgoing.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                route_incoming(&message, &reader_pending, &reader_outgoing, &handler);
            }
            reader_closed.store(true, Ordering::SeqCst);
            // Notify the adapter first so it can emit its terminal event, then
            // fail every in-flight call so no caller waits forever.
            handler(
                IncomingMessage::Closed,
                RpcResponder {
                    outgoing: reader_outgoing.clone(),
                },
            );
            let waiters: Vec<_> = lock(&reader_pending).drain().map(|(_, tx)| tx).collect();
            for tx in waiters {
                let _ = tx.send(Err(RpcError::Closed));
            }
        });

        Ok(Arc::new(Self {
            outgoing,
            pending,
            next_id: AtomicU64::new(0),
            child: AsyncMutex::new(child),
            closed,
        }))
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(super) fn notify(&self, method: &str, params: Value) {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params}).to_string();
        let _ = self.outgoing.send(line);
    }

    pub(super) fn respond(&self, id: Value, result: Value) {
        let line = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
        let _ = self.outgoing.send(line);
    }

    pub(super) async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        if self.is_closed() {
            return Err(RpcError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        let line =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        if self.outgoing.send(line).is_err() {
            lock(&self.pending).remove(&id);
            return Err(RpcError::Closed);
        }
        rx.await.unwrap_or(Err(RpcError::Closed))
    }

    /// Terminates the child and waits for it to exit; best-effort.
    pub(super) async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let mut child = self.child.lock().await;
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

/// Routes one parsed JSON-RPC line to a pending call or the adapter handler.
fn route_incoming(
    message: &Value,
    pending: &Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>,
    outgoing: &mpsc::UnboundedSender<String>,
    handler: &RpcMessageHandler,
) {
    let method = message.get("method").and_then(Value::as_str);
    let id = message.get("id");
    match (method, id) {
        (Some(method), Some(id)) if !id.is_null() => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            handler(
                IncomingMessage::Request {
                    id: id.clone(),
                    method: method.to_string(),
                    params,
                },
                RpcResponder {
                    outgoing: outgoing.clone(),
                },
            );
        }
        (Some(method), _) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            handler(
                IncomingMessage::Notification {
                    method: method.to_string(),
                    params,
                },
                RpcResponder {
                    outgoing: outgoing.clone(),
                },
            );
        }
        (None, Some(id)) => {
            let Some(numeric) = id.as_u64() else {
                return;
            };
            let Some(tx) = lock(pending).remove(&numeric) else {
                return;
            };
            let outcome = match message.get("error") {
                Some(error) if !error.is_null() => Err(RpcError::Remote(error.clone())),
                _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = tx.send(outcome);
        }
        (None, None) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;

    use super::super::catalog;
    use super::*;

    #[test]
    fn routes_catalog_entries_to_their_adapters() {
        let entries = catalog::catalog();
        assert!(entries.len() >= 5);
        for entry in &entries {
            let adapter = create_adapter(entry).expect("adapter for catalog entry");
            let any = adapter.as_ref() as &dyn Any;
            match entry.transport {
                AgentTransport::ClaudeSdk => {
                    assert!(any.downcast_ref::<claude::ClaudeAdapter>().is_some());
                }
                AgentTransport::CodexAppServer => {
                    assert!(any.downcast_ref::<codex::CodexAdapter>().is_some());
                }
                AgentTransport::Acp => {
                    assert!(any.downcast_ref::<acp::AcpAdapter>().is_some());
                }
            }
        }
    }

    #[tokio::test]
    async fn routes_responses_requests_and_notifications() {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = oneshot::channel();
        lock(&pending).insert(1, tx);
        let (outgoing, _outgoing_rx) = mpsc::unbounded_channel();
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let handler: RpcMessageHandler = Arc::new(move |message, _responder| {
            let label = match message {
                IncomingMessage::Notification { method, .. } => format!("notification:{method}"),
                IncomingMessage::Request { method, .. } => format!("request:{method}"),
                IncomingMessage::Closed => "closed".to_string(),
            };
            lock(&sink).push(label);
        });

        route_incoming(
            &json!({"jsonrpc": "2.0", "id": 1, "result": {"thread": {"id": "t-1"}}}),
            &pending,
            &outgoing,
            &handler,
        );
        let result = rx.await.unwrap().unwrap();
        assert_eq!(result, json!({"thread": {"id": "t-1"}}));
        assert!(lock(&pending).is_empty());

        route_incoming(
            &json!({"jsonrpc": "2.0", "method": "session/update", "params": {}}),
            &pending,
            &outgoing,
            &handler,
        );
        route_incoming(
            &json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {}}),
            &pending,
            &outgoing,
            &handler,
        );
        route_incoming(
            &json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "boom"}}),
            &pending,
            &outgoing,
            &handler,
        );
        assert_eq!(
            *lock(&seen),
            vec![
                "notification:session/update",
                "request:session/request_permission"
            ]
        );
    }

    #[tokio::test]
    async fn error_response_rejects_pending_call() {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = oneshot::channel();
        lock(&pending).insert(3, tx);
        let (outgoing, _outgoing_rx) = mpsc::unbounded_channel();
        let handler: RpcMessageHandler = Arc::new(|_, _| {});
        route_incoming(
            &json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32601, "message": "nope"}}),
            &pending,
            &outgoing,
            &handler,
        );
        match rx.await.unwrap() {
            Err(RpcError::Remote(error)) => {
                assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32601));
            }
            other => panic!("expected remote error, got {other:?}"),
        }
    }
}
