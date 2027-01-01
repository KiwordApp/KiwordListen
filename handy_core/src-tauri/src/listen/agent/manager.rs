//! Agent chat session manager and runtime lifecycle (design D1, D4, D8).
//!
//! `AgentChatManager` owns the per-conversation runtimes: the adapter of the
//! agent serving the conversation, the one active turn, and the per-session
//! event counter. Turns run on background Tokio tasks, so they keep streaming
//! while the user looks at another page or conversation. Streaming text is
//! coalesced before crossing IPC; the assistant row is finalized in `listen.db`
//! when the turn completes, stops, or fails.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

use super::catalog::{self, AgentCatalogEntry, AgentPermissionMode};
use super::event::{
    AdapterError, AgentAdapter, AgentEvent, ListenAgentChatEvent, MessageBlock, MessageRole,
    MessageStatus, TurnAttachment, TurnRequest, PERMISSION_DENY_OPTION,
};
use super::handoff;
use super::store::{NewAgentMessage, StoredAgentMessage};
use super::validate::{log_agent_error, validate_prompt, InputError};
use crate::listen::storage::StorageManager;

/// Longest title derived from a first user message.
const TITLE_MAX_CHARS: usize = 60;

/// Error codes attached to a transcript error block and a `TurnFailed` event.
mod error_codes {
    pub const AGENT_UNAVAILABLE: &str = "agentUnavailable";
    pub const SPAWN_FAILED: &str = "spawnFailed";
    pub const PROTOCOL_ERROR: &str = "protocolError";
    pub const PROCESS_EXITED: &str = "processExited";
}

/// Creates the adapter that drives one catalog agent (implemented by the
/// protocol adapter router in Group 4, faked in unit tests).
pub trait AdapterFactory: Send + Sync {
    fn create(&self, entry: &AgentCatalogEntry) -> Result<Arc<dyn AgentAdapter>, AdapterError>;
}

/// Pushes one normalized event batch to the webview; tests capture it in a
/// vector, production emits [`ListenAgentChatEvent`].
pub type EventEmitter = Arc<dyn Fn(ListenAgentChatEvent) + Send + Sync>;

/// Timings for turn streaming and runtime lifecycle safeguards.
#[derive(Debug, Clone)]
pub struct AgentChatConfig {
    /// Delay before coalesced text deltas are flushed.
    pub coalesce_interval: Duration,
    /// Idle window before a warm protocol child is evicted.
    pub idle_ttl: Duration,
    /// Time a cancelled turn gets to end before its child is force-killed.
    pub cancel_grace: Duration,
    /// Interval between idle eviction sweeps.
    pub eviction_interval: Duration,
}

impl Default for AgentChatConfig {
    fn default() -> Self {
        Self {
            coalesce_interval: Duration::from_millis(60),
            // Design D8: warm Codex/ACP children are evicted after ~5 minutes.
            idle_ttl: Duration::from_secs(300),
            cancel_grace: Duration::from_secs(5),
            eviction_interval: Duration::from_secs(60),
        }
    }
}

/// Failure categories surfaced by the manager; command boundaries map these
/// to user-facing strings without echoing message bodies (design D10).
#[derive(Debug)]
pub enum ChatError {
    SessionNotFound(String),
    UnknownAgent(String),
    AlreadyRunning(String),
    NotRunning(String),
    PermissionNotFound(String),
    Input(InputError),
    Adapter(AdapterError),
    Storage(anyhow::Error),
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionNotFound(id) => write!(f, "session {id} not found"),
            Self::UnknownAgent(id) => write!(f, "unknown agent {id}"),
            Self::AlreadyRunning(_) => f.write_str("a turn is already running for this session"),
            Self::NotRunning(_) => f.write_str("no turn is running for this session"),
            Self::PermissionNotFound(id) => write!(f, "permission request {id} is not pending"),
            Self::Input(e) => e.fmt(f),
            Self::Adapter(e) => e.fmt(f),
            Self::Storage(e) => write!(f, "storage error: {e:#}"),
        }
    }
}

impl std::error::Error for ChatError {}

/// Result of accepting one user message: the persisted rows the frontend
/// reconciles its optimistic message against, plus the streaming assistant
/// row created for the turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SendOutcome {
    pub turn_id: String,
    pub agent: String,
    pub user_message: StoredAgentMessage,
    pub assistant_message_id: i64,
    pub assistant_message_seq: i64,
    /// Switch boundary persisted before the user message when the target agent
    /// differed from the last one (design D6).
    pub switch_message: Option<StoredAgentMessage>,
}

/// One turn in flight; the turn task is the single writer of its blocks.
struct ActiveTurn {
    turn_id: String,
    adapter: Arc<dyn AgentAdapter>,
    /// Synthetic events (permission answers) are injected through the same
    /// channel the adapter streams on.
    events: UnboundedSender<AgentEvent>,
    cancel_requested: Arc<AtomicBool>,
    pending_permissions: Arc<Mutex<HashSet<String>>>,
}

/// Runtime of one conversation, independent of the visible page (design D8).
struct SessionRuntime {
    agent: String,
    adapter: Arc<dyn AgentAdapter>,
    active: Option<ActiveTurn>,
    last_activity: Instant,
}

struct Inner {
    storage: Arc<StorageManager>,
    factory: Arc<dyn AdapterFactory>,
    emit: EventEmitter,
    config: AgentChatConfig,
    sessions: Mutex<HashMap<String, SessionRuntime>>,
    /// Per-session event counters; kept for the app lifetime so late events of
    /// a closed session never reuse a sequence number.
    seqs: Mutex<HashMap<String, u64>>,
}

/// Tauri-managed handle to the agent chat runtime (design D1); cheap to clone.
#[derive(Clone)]
pub struct AgentChatManager {
    inner: Arc<Inner>,
}

impl AgentChatManager {
    /// Builds the manager and finalizes rows a crash left `streaming`
    /// (design D4).
    pub fn new(
        storage: Arc<StorageManager>,
        factory: Arc<dyn AdapterFactory>,
        emit: EventEmitter,
        config: AgentChatConfig,
    ) -> Self {
        match storage.finalize_orphaned_agent_messages() {
            Ok(0) => {}
            Ok(n) => log::info!("agent chat finalized {n} orphaned streaming message(s)"),
            Err(error) => log::warn!("agent chat startup sweep failed: {error:#}"),
        }
        Self {
            inner: Arc::new(Inner {
                storage,
                factory,
                emit,
                config,
                sessions: Mutex::new(HashMap::new()),
                seqs: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Whether a turn is currently running for the conversation.
    pub fn is_running(&self, session_id: &str) -> bool {
        self.sessions()
            .get(session_id)
            .is_some_and(|runtime| runtime.active.is_some())
    }

    /// Accepts one user message, persists it, and starts the turn on a
    /// background task. Rejects a second send while a turn is running.
    pub async fn send_message(
        &self,
        session_id: &str,
        prompt: &str,
        agent: Option<&str>,
    ) -> Result<SendOutcome, ChatError> {
        self.send_message_with_options(session_id, prompt, agent, None, None, Vec::new())
            .await
    }

    /// Same as [`send_message`], with an optional model override for this turn
    /// (the adapter keeps the agent's default when `model` is `None`).
    pub async fn send_message_with_model(
        &self,
        session_id: &str,
        prompt: &str,
        agent: Option<&str>,
        model: Option<&str>,
    ) -> Result<SendOutcome, ChatError> {
        self.send_message_with_options(session_id, prompt, agent, model, None, Vec::new())
            .await
    }

    /// Same as [`send_message`], with optional model and permission overrides
    /// for this turn (`None` keeps the agent default and Ask mode) and local
    /// files attached to the user message. An attachment-only message is
    /// accepted when `prompt` is empty.
    pub async fn send_message_with_options(
        &self,
        session_id: &str,
        prompt: &str,
        agent: Option<&str>,
        model: Option<&str>,
        permission_mode: Option<AgentPermissionMode>,
        attachments: Vec<TurnAttachment>,
    ) -> Result<SendOutcome, ChatError> {
        if attachments.is_empty() || !prompt.trim().is_empty() {
            validate_prompt(prompt).map_err(ChatError::Input)?;
        }
        let mut request_prompt = adapter_prompt(prompt, &attachments);
        let session = self
            .inner
            .storage
            .agent_session(session_id)
            .map_err(ChatError::Storage)?
            .ok_or_else(|| ChatError::SessionNotFound(session_id.to_string()))?;

        let agent_id = agent.unwrap_or(&session.last_agent).to_string();
        let entry =
            catalog::find(&agent_id).ok_or_else(|| ChatError::UnknownAgent(agent_id.clone()))?;
        let transport = entry.transport.as_str().to_string();
        let turn_id = uuid::Uuid::new_v4().to_string();
        let now = now_millis();

        // Everything up to installing the active turn runs under the sessions
        // lock, so a concurrent send is rejected instead of interleaving rows.
        let (
            outcome,
            events_rx,
            events_tx,
            cancel_requested,
            pending_permissions,
            adapter,
            native_id,
            old_adapter,
        ) = {
            let mut sessions = self.sessions();
            if sessions
                .get(session_id)
                .is_some_and(|runtime| runtime.active.is_some())
            {
                return Err(ChatError::AlreadyRunning(session_id.to_string()));
            }

            // Reuse the runtime's adapter while the conversation stays on the
            // same agent; a switch builds a fresh adapter for the new one.
            let reuse_runtime = sessions
                .get(session_id)
                .is_some_and(|runtime| runtime.agent == agent_id);
            let adapter = if reuse_runtime {
                Arc::clone(&sessions[session_id].adapter)
            } else {
                self.inner
                    .factory
                    .create(&entry)
                    .map_err(ChatError::Adapter)?
            };

            let native_id = self
                .inner
                .storage
                .agent_native_handle(session_id, &agent_id)
                .map_err(ChatError::Storage)?
                .and_then(|handle| handle.native_id);

            let switched = session.last_agent != agent_id;
            let history = self
                .inner
                .storage
                .list_agent_messages(session_id)
                .map_err(ChatError::Storage)?;
            let handoff_excerpt =
                if needs_handoff(&history, &agent_id, switched, native_id.is_some()) {
                    handoff::build_handoff_context(&history)
                } else {
                    None
                };
            if let Some(excerpt) = &handoff_excerpt {
                request_prompt = format!("{excerpt}\n\n{request_prompt}");
            }
            let switch_message = if switched {
                Some(
                    self.inner
                        .storage
                        .append_agent_switch(
                            NewAgentMessage {
                                session_id: session_id.to_string(),
                                turn_id: None,
                                agent: agent_id.clone(),
                                role: MessageRole::Assistant,
                                blocks: vec![MessageBlock::Switch {
                                    from_agent: Some(session.last_agent.clone()),
                                    to_agent: agent_id.clone(),
                                    resumed: native_id.is_some(),
                                    handoff: handoff_excerpt.is_some(),
                                }],
                                status: MessageStatus::Complete,
                                created_at: now,
                            },
                            &agent_id,
                        )
                        .map_err(ChatError::Storage)?,
                )
            } else {
                None
            };

            let mut user_blocks = Vec::with_capacity(attachments.len() + 1);
            if !prompt.trim().is_empty() {
                user_blocks.push(MessageBlock::Text {
                    text: prompt.to_string(),
                });
            }
            user_blocks.extend(attachments.iter().map(|attachment| {
                MessageBlock::Attachment {
                    name: attachment.name.clone(),
                    path: attachment.path.clone(),
                }
            }));
            let user_message = self.append_message(NewAgentMessage {
                session_id: session_id.to_string(),
                turn_id: Some(turn_id.clone()),
                agent: agent_id.clone(),
                role: MessageRole::User,
                blocks: user_blocks,
                status: MessageStatus::Complete,
                created_at: now,
            })?;

            // The assistant row is created upfront so `TurnStarted` can carry
            // its id; its blocks are filled in as the turn runs and finalized
            // once it ends (design D4).
            let assistant = self.append_message(NewAgentMessage {
                session_id: session_id.to_string(),
                turn_id: Some(turn_id.clone()),
                agent: agent_id.clone(),
                role: MessageRole::Assistant,
                blocks: Vec::new(),
                status: MessageStatus::Streaming,
                created_at: now,
            })?;

            // Design D5: an untitled conversation takes its title from the
            // first user message, or from the first attachment when the
            // message has only files. Best-effort: the turn still runs
            // otherwise.
            if session.title.trim().is_empty() {
                let title_source = if prompt.trim().is_empty() {
                    attachments
                        .first()
                        .map(|attachment| attachment.name.as_str())
                        .unwrap_or("")
                } else {
                    prompt
                };
                if !title_source.trim().is_empty() {
                    if let Err(error) = self
                        .inner
                        .storage
                        .rename_agent_session(session_id, &derive_title(title_source))
                    {
                        log_agent_error(session_id, &agent_id, &transport, "rename_session");
                        log::warn!("agent chat rename failed: {error:#}");
                    }
                }
            }

            let mut old_adapter = None;
            if !reuse_runtime {
                if let Some(previous) = sessions.remove(session_id) {
                    old_adapter = Some(previous.adapter);
                }
            }

            let (events_tx, events_rx) = mpsc::unbounded_channel();
            let cancel_requested = Arc::new(AtomicBool::new(false));
            let pending_permissions = Arc::new(Mutex::new(HashSet::new()));

            let runtime =
                sessions
                    .entry(session_id.to_string())
                    .or_insert_with(|| SessionRuntime {
                        agent: agent_id.clone(),
                        adapter: Arc::clone(&adapter),
                        active: None,
                        last_activity: Instant::now(),
                    });
            runtime.agent = agent_id.clone();
            runtime.adapter = Arc::clone(&adapter);
            runtime.last_activity = Instant::now();
            runtime.active = Some(ActiveTurn {
                turn_id: turn_id.clone(),
                adapter: Arc::clone(&adapter),
                events: events_tx.clone(),
                cancel_requested: Arc::clone(&cancel_requested),
                pending_permissions: Arc::clone(&pending_permissions),
            });

            let outcome = SendOutcome {
                turn_id: turn_id.clone(),
                agent: agent_id.clone(),
                user_message,
                assistant_message_id: assistant.id,
                assistant_message_seq: assistant.seq,
                switch_message,
            };
            (
                outcome,
                events_rx,
                events_tx,
                cancel_requested,
                pending_permissions,
                adapter,
                native_id,
                old_adapter,
            )
        };

        // Shutting the previous adapter down yields; do it after the lock is
        // released so the future stays `Send`.
        if let Some(old) = old_adapter {
            let _ = old.shutdown().await;
        }

        self.emit_event(
            session_id,
            Some(&turn_id),
            AgentEvent::TurnStarted {
                message_id: outcome.assistant_message_id,
                message_seq: outcome.assistant_message_seq,
            },
        );

        let run = TurnRun {
            session_id: session_id.to_string(),
            turn_id: turn_id.clone(),
            agent: agent_id,
            transport,
            message_id: outcome.assistant_message_id,
            adapter: adapter.clone(),
            events_rx,
            events_tx,
            cancel_requested,
            pending_permissions,
            request: TurnRequest {
                session_id: session_id.to_string(),
                turn_id,
                prompt: request_prompt,
                cwd: PathBuf::from(&session.cwd),
                native_id,
                model: model
                    .map(str::trim)
                    .filter(|model| !model.is_empty())
                    .map(str::to_string),
                permission_mode,
            },
        };
        tokio::spawn(run_turn(self.clone(), run));
        Ok(outcome)
    }

    /// Stops the running turn: asks the protocol to cancel, then force-kills
    /// the child if the turn is still running after the grace period (D8).
    pub async fn stop_turn(&self, session_id: &str) -> Result<(), ChatError> {
        let (adapter, turn_id, cancel_requested) = {
            let sessions = self.sessions();
            let runtime = sessions
                .get(session_id)
                .ok_or_else(|| ChatError::NotRunning(session_id.to_string()))?;
            let active = runtime
                .active
                .as_ref()
                .ok_or_else(|| ChatError::NotRunning(session_id.to_string()))?;
            (
                Arc::clone(&active.adapter),
                active.turn_id.clone(),
                Arc::clone(&active.cancel_requested),
            )
        };
        cancel_requested.store(true, Ordering::SeqCst);
        match adapter.cancel_turn().await {
            Ok(()) | Err(AdapterError::NotRunning) => {}
            Err(error) => return Err(ChatError::Adapter(error)),
        }

        let manager = self.clone();
        let session_id = session_id.to_string();
        let grace = self.inner.config.cancel_grace;
        tokio::spawn(async move {
            tokio::time::sleep(grace).await;
            if manager.active_turn_id(&session_id).as_deref() == Some(turn_id.as_str()) {
                log::warn!(
                    "agent chat cancel grace elapsed; forcing child shutdown for session {session_id}"
                );
                let _ = adapter.shutdown().await;
            }
        });
        Ok(())
    }

    /// Answers a pending permission request of the running turn.
    pub async fn answer_permission(
        &self,
        session_id: &str,
        permission_id: &str,
        option_id: &str,
    ) -> Result<(), ChatError> {
        let (adapter, events, pending) = {
            let sessions = self.sessions();
            let runtime = sessions
                .get(session_id)
                .ok_or_else(|| ChatError::NotRunning(session_id.to_string()))?;
            let active = runtime
                .active
                .as_ref()
                .ok_or_else(|| ChatError::NotRunning(session_id.to_string()))?;
            (
                Arc::clone(&active.adapter),
                active.events.clone(),
                Arc::clone(&active.pending_permissions),
            )
        };
        let is_pending = lock(&pending).contains(permission_id);
        if !is_pending {
            return Err(ChatError::PermissionNotFound(permission_id.to_string()));
        }
        adapter
            .answer_permission(permission_id, option_id)
            .await
            .map_err(ChatError::Adapter)?;
        // Record the resolution through the turn's event pipeline; an adapter
        // reporting the same resolution on its stream is idempotent.
        let _ = events.send(AgentEvent::PermissionResolved {
            id: permission_id.to_string(),
            option_id: option_id.to_string(),
        });
        Ok(())
    }

    /// Closes a conversation: denies pending permissions, stops the turn, and
    /// terminates the agent child (design D10). Used when deleting a session.
    pub async fn close_session(&self, session_id: &str) {
        let Some(runtime) = self.sessions().remove(session_id) else {
            return;
        };
        if let Some(active) = runtime.active {
            let pending: Vec<String> = lock(&active.pending_permissions).iter().cloned().collect();
            for id in pending {
                if active
                    .adapter
                    .answer_permission(&id, PERMISSION_DENY_OPTION)
                    .await
                    .is_ok()
                {
                    let _ = active.events.send(AgentEvent::PermissionResolved {
                        id: id.clone(),
                        option_id: PERMISSION_DENY_OPTION.to_string(),
                    });
                }
            }
            active.cancel_requested.store(true, Ordering::SeqCst);
            let _ = active.adapter.cancel_turn().await;
        }
        let _ = runtime.adapter.shutdown().await;
    }

    /// Terminates every agent child; called on app exit (design D8).
    pub async fn shutdown_all(&self) {
        let runtimes: Vec<SessionRuntime> = {
            let mut sessions = self.sessions();
            sessions.drain().map(|(_, runtime)| runtime).collect()
        };
        for runtime in runtimes {
            if let Some(active) = runtime.active {
                active.cancel_requested.store(true, Ordering::SeqCst);
            }
            let _ = runtime.adapter.shutdown().await;
        }
    }

    /// Evicts warm children idle for longer than `idle_ttl`; the next turn
    /// resumes transparently from the stored native id (design D8).
    pub async fn evict_idle(&self) {
        self.evict_idle_at(Instant::now()).await;
    }

    /// Starts the background idle eviction loop. Uses Tauri's runtime handle
    /// because it is called from the synchronous app `setup` hook, outside any
    /// Tokio runtime context.
    pub fn start_idle_eviction(&self) {
        let manager = self.clone();
        let interval = self.inner.config.eviction_interval;
        tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                manager.evict_idle().await;
            }
        });
    }

    async fn evict_idle_at(&self, now: Instant) {
        let ttl = self.inner.config.idle_ttl;
        let expired: Vec<Arc<dyn AgentAdapter>> = {
            let mut sessions = self.sessions();
            let ids: Vec<String> = sessions
                .iter()
                .filter(|(_, runtime)| {
                    runtime.active.is_none()
                        && now.saturating_duration_since(runtime.last_activity) >= ttl
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| sessions.remove(&id).map(|runtime| runtime.adapter))
                .collect()
        };
        for adapter in expired {
            let _ = adapter.shutdown().await;
        }
    }

    fn active_turn_id(&self, session_id: &str) -> Option<String> {
        self.sessions()
            .get(session_id)
            .and_then(|runtime| runtime.active.as_ref().map(|a| a.turn_id.clone()))
    }

    fn append_message(&self, message: NewAgentMessage) -> Result<StoredAgentMessage, ChatError> {
        self.inner
            .storage
            .append_agent_message(message)
            .map_err(ChatError::Storage)
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<String, SessionRuntime>> {
        lock(&self.inner.sessions)
    }

    fn next_seq(&self, session_id: &str) -> u64 {
        let mut seqs = lock(&self.inner.seqs);
        let next = seqs.entry(session_id.to_string()).or_insert(0);
        *next += 1;
        *next
    }

    fn emit_event(&self, session_id: &str, turn_id: Option<&str>, event: AgentEvent) {
        let event = ListenAgentChatEvent {
            session_id: session_id.to_string(),
            turn_id: turn_id.map(str::to_string),
            seq: self.next_seq(session_id),
            event,
        };
        (self.inner.emit)(event);
    }
}

/// Everything one background turn task needs.
struct TurnRun {
    session_id: String,
    turn_id: String,
    agent: String,
    transport: String,
    message_id: i64,
    adapter: Arc<dyn AgentAdapter>,
    events_rx: UnboundedReceiver<AgentEvent>,
    events_tx: UnboundedSender<AgentEvent>,
    cancel_requested: Arc<AtomicBool>,
    pending_permissions: Arc<Mutex<HashSet<String>>>,
    request: TurnRequest,
}

/// Terminal state recorded by the first terminal event of a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnOutcome {
    Completed,
    Stopped,
    Failed,
}

/// Mutable transcript state owned by one turn task.
struct TurnState {
    blocks: Vec<MessageBlock>,
    /// Whether deltas append to the trailing text block.
    text_open: bool,
    pending_text: String,
    flush_deadline: Option<tokio::time::Instant>,
    outcome: Option<TurnOutcome>,
}

impl TurnState {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            text_open: false,
            pending_text: String::new(),
            flush_deadline: None,
            outcome: None,
        }
    }
}

/// Borrowed identity of the turn being processed.
struct TurnCtx<'a> {
    manager: &'a AgentChatManager,
    session_id: &'a str,
    turn_id: &'a str,
    agent: &'a str,
    transport: &'a str,
}

/// Streams one turn: routes adapter events into the assistant row, coalesces
/// text deltas, and finalizes the row once the adapter's turn ends.
async fn run_turn(manager: AgentChatManager, run: TurnRun) {
    let TurnRun {
        session_id,
        turn_id,
        agent,
        transport,
        message_id,
        adapter,
        mut events_rx,
        events_tx,
        cancel_requested,
        pending_permissions,
        request,
    } = run;
    let ctx = TurnCtx {
        manager: &manager,
        session_id: &session_id,
        turn_id: &turn_id,
        agent: &agent,
        transport: &transport,
    };
    let mut state = TurnState::new();

    let mut turn_fut = Box::pin(adapter.start_turn(request, events_tx));
    let mut start_result: Option<Result<(), AdapterError>> = None;
    loop {
        tokio::select! {
            biased;
            event = events_rx.recv() => match event {
                Some(event) => apply_event(&ctx, &mut state, &pending_permissions, event),
                // Unreachable while this task holds the adapter's sender.
                None => break,
            },
            _ = tokio::time::sleep_until(
                state.flush_deadline.unwrap_or_else(tokio::time::Instant::now)
            ), if state.flush_deadline.is_some() => {
                flush_text(&ctx, &mut state);
            }
            result = &mut turn_fut => {
                start_result = Some(result);
                break;
            }
        }
    }

    // The adapter may have buffered frames before its turn future resolved.
    while let Ok(event) = events_rx.try_recv() {
        apply_event(&ctx, &mut state, &pending_permissions, event);
    }
    flush_text(&ctx, &mut state);

    let cancelled = cancel_requested.load(Ordering::SeqCst);
    let outcome = match state.outcome {
        Some(TurnOutcome::Completed) => TurnOutcome::Completed,
        Some(TurnOutcome::Failed) if !cancelled => TurnOutcome::Failed,
        Some(_) if cancelled => TurnOutcome::Stopped,
        Some(outcome) => outcome,
        None if cancelled => TurnOutcome::Stopped,
        None => {
            let code = match start_result {
                Some(Err(error)) => error_code(error),
                _ => error_codes::PROCESS_EXITED,
            };
            state.blocks.push(MessageBlock::Error {
                code: code.to_string(),
            });
            manager.emit_event(
                &session_id,
                Some(&turn_id),
                AgentEvent::TurnFailed {
                    code: code.to_string(),
                },
            );
            TurnOutcome::Failed
        }
    };
    // The adapter ended the turn on its own after a cancel without a terminal
    // event: surface the stop so the frontend clears its running state.
    if outcome == TurnOutcome::Stopped && state.outcome.is_none() {
        manager.emit_event(&session_id, Some(&turn_id), AgentEvent::TurnStopped);
    }

    let status = match outcome {
        TurnOutcome::Completed => MessageStatus::Complete,
        TurnOutcome::Stopped => MessageStatus::Stopped,
        TurnOutcome::Failed => MessageStatus::Failed,
    };
    if let Err(error) =
        manager
            .inner
            .storage
            .finalize_agent_message(message_id, &state.blocks, status)
    {
        log_agent_error(&session_id, &agent, &transport, "finalize_message");
        log::warn!("agent chat finalize failed: {error:#}");
    }

    // Detach the turn from the runtime, or shut the adapter down when the
    // session was closed meanwhile and no runtime owns it anymore.
    let still_attached = {
        let mut sessions = manager.sessions();
        match sessions.get_mut(&session_id) {
            Some(runtime) if Arc::ptr_eq(&runtime.adapter, &adapter) => {
                runtime.active = None;
                runtime.last_activity = Instant::now();
                true
            }
            _ => false,
        }
    };
    if !still_attached {
        let _ = adapter.shutdown().await;
    }
}

/// Maps one adapter event onto the turn's blocks and forwards it to the
/// webview (text deltas are coalesced and emitted on flush).
fn apply_event(
    ctx: &TurnCtx<'_>,
    state: &mut TurnState,
    pending_permissions: &Arc<Mutex<HashSet<String>>>,
    event: AgentEvent,
) {
    match event {
        AgentEvent::TextDelta { text } => {
            state.pending_text.push_str(&text);
            if state.flush_deadline.is_none() {
                state.flush_deadline =
                    Some(tokio::time::Instant::now() + ctx.manager.inner.config.coalesce_interval);
            }
        }
        // The manager creates the streaming row and owns `TurnStarted`.
        AgentEvent::TurnStarted { .. } => {}
        AgentEvent::MessageCompleted => {
            flush_text(ctx, state);
            state.text_open = false;
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::MessageCompleted,
            );
        }
        AgentEvent::SessionNativeId { native_id } => {
            if let Err(error) = ctx.manager.inner.storage.upsert_agent_native_handle(
                ctx.session_id,
                ctx.agent,
                ctx.transport,
                Some(&native_id),
                None,
                now_millis(),
            ) {
                log_agent_error(
                    ctx.session_id,
                    ctx.agent,
                    ctx.transport,
                    "persist_native_id",
                );
                log::warn!("agent chat native id persist failed: {error:#}");
            }
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::SessionNativeId {
                    native_id: native_id.clone(),
                },
            );
        }
        AgentEvent::ToolCallStarted { id, name, input } => {
            flush_text(ctx, state);
            state.text_open = false;
            state.blocks.push(MessageBlock::ToolCall {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
                output: None,
                is_error: false,
                completed: false,
            });
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::ToolCallStarted {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                },
            );
        }
        AgentEvent::ToolCallCompleted {
            id,
            output,
            is_error,
        } => {
            flush_text(ctx, state);
            if let Some(MessageBlock::ToolCall {
                output: block_output,
                is_error: block_error,
                completed,
                ..
            }) =
                state.blocks.iter_mut().rev().find(
                    |block| matches!(block, MessageBlock::ToolCall { id: bid, .. } if bid == &id),
                )
            {
                *block_output = output.clone();
                *block_error = is_error;
                *completed = true;
            }
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::ToolCallCompleted {
                    id: id.clone(),
                    output: output.clone(),
                    is_error,
                },
            );
        }
        AgentEvent::PermissionRequested {
            id,
            title,
            detail,
            options,
        } => {
            flush_text(ctx, state);
            state.text_open = false;
            state.blocks.push(MessageBlock::Permission {
                id: id.clone(),
                title: title.clone(),
                detail: detail.clone(),
                options: options.clone(),
                resolution: None,
            });
            lock(pending_permissions).insert(id.clone());
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::PermissionRequested {
                    id: id.clone(),
                    title: title.clone(),
                    detail: detail.clone(),
                    options: options.clone(),
                },
            );
        }
        AgentEvent::PermissionResolved { id, option_id } => {
            flush_text(ctx, state);
            let was_pending = lock(pending_permissions).remove(&id);
            let mut block_updated = false;
            if let Some(resolution) = state.blocks.iter_mut().rev().find_map(|block| match block {
                MessageBlock::Permission {
                    id: bid,
                    resolution,
                    ..
                } if bid == &id => Some(resolution),
                _ => None,
            }) {
                if resolution.is_none() {
                    *resolution = Some(option_id.clone());
                    block_updated = true;
                }
            }
            if was_pending || block_updated {
                ctx.manager.emit_event(
                    ctx.session_id,
                    Some(ctx.turn_id),
                    AgentEvent::PermissionResolved {
                        id: id.clone(),
                        option_id: option_id.clone(),
                    },
                );
            }
        }
        AgentEvent::TurnCompleted { usage } => {
            if state.outcome.is_none() {
                flush_text(ctx, state);
                state.outcome = Some(TurnOutcome::Completed);
                ctx.manager.emit_event(
                    ctx.session_id,
                    Some(ctx.turn_id),
                    AgentEvent::TurnCompleted { usage },
                );
            }
        }
        AgentEvent::TurnFailed { code } => {
            if state.outcome.is_none() {
                flush_text(ctx, state);
                state
                    .blocks
                    .push(MessageBlock::Error { code: code.clone() });
                state.outcome = Some(TurnOutcome::Failed);
                ctx.manager.emit_event(
                    ctx.session_id,
                    Some(ctx.turn_id),
                    AgentEvent::TurnFailed { code },
                );
            }
        }
        AgentEvent::TurnStopped => {
            if state.outcome.is_none() {
                flush_text(ctx, state);
                state.outcome = Some(TurnOutcome::Stopped);
                ctx.manager
                    .emit_event(ctx.session_id, Some(ctx.turn_id), AgentEvent::TurnStopped);
            }
        }
        AgentEvent::Notice { code } => {
            flush_text(ctx, state);
            state
                .blocks
                .push(MessageBlock::Notice { code: code.clone() });
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::Notice { code: code.clone() },
            );
        }
        AgentEvent::ProcessExited { code } => {
            ctx.manager.emit_event(
                ctx.session_id,
                Some(ctx.turn_id),
                AgentEvent::ProcessExited { code },
            );
        }
    }
}

/// Appends accumulated text to the trailing text block (opening a new block
/// after a structural event) and emits the coalesced delta.
fn flush_text(ctx: &TurnCtx<'_>, state: &mut TurnState) {
    state.flush_deadline = None;
    if state.pending_text.is_empty() {
        return;
    }
    let text = std::mem::take(&mut state.pending_text);
    match state.blocks.last_mut() {
        Some(MessageBlock::Text { text: block }) if state.text_open => block.push_str(&text),
        _ => {
            state.blocks.push(MessageBlock::Text { text: text.clone() });
            state.text_open = true;
        }
    }
    ctx.manager.emit_event(
        ctx.session_id,
        Some(ctx.turn_id),
        AgentEvent::TextDelta { text },
    );
}

/// Stable transcript error code for an adapter failure category.
fn error_code(error: AdapterError) -> &'static str {
    match error {
        AdapterError::Unavailable => error_codes::AGENT_UNAVAILABLE,
        AdapterError::SpawnFailed => error_codes::SPAWN_FAILED,
        AdapterError::NotRunning | AdapterError::PermissionNotFound => error_codes::PROTOCOL_ERROR,
        AdapterError::Protocol => error_codes::PROTOCOL_ERROR,
    }
}

/// First-message title: first non-empty line, truncated to a short preview.
fn derive_title(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let mut title: String = line.chars().take(TITLE_MAX_CHARS).collect();
    if line.chars().count() > TITLE_MAX_CHARS {
        title.push('…');
    }
    title
}

/// Whether the target agent should receive a prior-context handoff for this
/// turn: the turn switches to an agent with no native session to resume, or the
/// conversation still waits for the first completed reply of a fresh agent
/// after an earlier switch.
fn needs_handoff(
    messages: &[StoredAgentMessage],
    agent_id: &str,
    switched: bool,
    resumes_native: bool,
) -> bool {
    if switched {
        return !resumes_native;
    }
    let Some((switch_seq, to_agent, resumed)) = last_switch(messages) else {
        return false;
    };
    if resumed || to_agent != agent_id {
        return false;
    }
    !messages.iter().any(|message| {
        message.seq > switch_seq
            && message.role == MessageRole::Assistant
            && message.status == MessageStatus::Complete
            && message
                .blocks
                .iter()
                .any(|block| matches!(block, MessageBlock::Text { .. } | MessageBlock::ToolCall { .. }))
    })
}

/// The most recent switch boundary as `(seq, to_agent, resumed)`.
fn last_switch(messages: &[StoredAgentMessage]) -> Option<(i64, String, bool)> {
    messages.iter().rev().find_map(|message| {
        message.blocks.iter().find_map(|block| match block {
            MessageBlock::Switch {
                to_agent, resumed, ..
            } => Some((message.seq, to_agent.clone(), *resumed)),
            _ => None,
        })
    })
}

/// Builds the prompt handed to the agent: the user's text followed by the
/// local paths of any attached files, one per line.
fn adapter_prompt(prompt: &str, attachments: &[TurnAttachment]) -> String {
    if attachments.is_empty() {
        return prompt.to_string();
    }
    let mut parts = Vec::new();
    if !prompt.trim().is_empty() {
        parts.push(prompt.trim_end().to_string());
        parts.push(String::new());
    }
    parts.push("The user attached these local files as reference material:".to_string());
    for attachment in attachments {
        parts.push(format!("- {}: {}", attachment.name, attachment.path));
    }
    parts.join("\n")
}

fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use async_trait::async_trait;
    use tokio::sync::Notify;

    use super::super::event::{PermissionOption, TurnUsage};
    use super::*;

    #[derive(Default)]
    struct FakeCalls {
        requests: Vec<TurnRequest>,
        cancelled: usize,
        shutdown: usize,
        answered: Vec<(String, String)>,
    }

    struct FakeShared {
        calls: Mutex<FakeCalls>,
        shutdown_notify: Notify,
    }

    impl Default for FakeShared {
        fn default() -> Self {
            Self {
                calls: Mutex::new(FakeCalls::default()),
                shutdown_notify: Notify::new(),
            }
        }
    }

    /// Scripted behavior of one fake adapter (one variant per test scenario).
    #[derive(Clone)]
    enum FakeMode {
        /// Emits the scripted events, then ends the turn.
        Script(Vec<AgentEvent>),
        /// Fails before emitting anything.
        StartFails(AdapterError),
        /// Holds the turn open until `release`, then emits the script.
        Gated {
            release: Arc<Notify>,
            script: Vec<AgentEvent>,
        },
        /// Emits the script and holds the turn open for streaming assertions.
        StreamThenWait(Vec<AgentEvent>),
        /// Waits for a protocol cancel; optionally emits `TurnStopped`.
        Cancellable { emit_stopped: bool },
        /// Ignores protocol cancel; only a forced shutdown ends the turn.
        HangUntilShutdown,
        /// Raises one permission request and waits for shutdown.
        Permission {
            id: String,
            options: Vec<PermissionOption>,
        },
    }

    struct FakeAdapter {
        mode: FakeMode,
        shared: Arc<FakeShared>,
        cancel_notify: Arc<Notify>,
    }

    fn send_all(events: &UnboundedSender<AgentEvent>, script: &[AgentEvent]) {
        for event in script {
            let _ = events.send(event.clone());
        }
    }

    #[async_trait]
    impl AgentAdapter for FakeAdapter {
        async fn start_turn(
            &self,
            request: TurnRequest,
            events: UnboundedSender<AgentEvent>,
        ) -> Result<(), AdapterError> {
            lock(&self.shared.calls).requests.push(request);
            match &self.mode {
                FakeMode::Script(script) => {
                    send_all(&events, script);
                    Ok(())
                }
                FakeMode::StartFails(error) => Err(*error),
                FakeMode::Gated { release, script } => {
                    release.notified().await;
                    send_all(&events, script);
                    Ok(())
                }
                FakeMode::StreamThenWait(script) => {
                    send_all(&events, script);
                    self.shared.shutdown_notify.notified().await;
                    Ok(())
                }
                FakeMode::Cancellable { emit_stopped } => {
                    self.cancel_notify.notified().await;
                    if *emit_stopped {
                        let _ = events.send(AgentEvent::TurnStopped);
                    }
                    Ok(())
                }
                FakeMode::HangUntilShutdown => {
                    self.shared.shutdown_notify.notified().await;
                    Ok(())
                }
                FakeMode::Permission { id, options } => {
                    let _ = events.send(AgentEvent::PermissionRequested {
                        id: id.clone(),
                        title: "Run tool".to_string(),
                        detail: "echo hi".to_string(),
                        options: options.clone(),
                    });
                    self.shared.shutdown_notify.notified().await;
                    Ok(())
                }
            }
        }

        async fn cancel_turn(&self) -> Result<(), AdapterError> {
            lock(&self.shared.calls).cancelled += 1;
            self.cancel_notify.notify_one();
            Ok(())
        }

        async fn answer_permission(
            &self,
            permission_id: &str,
            option_id: &str,
        ) -> Result<(), AdapterError> {
            lock(&self.shared.calls)
                .answered
                .push((permission_id.to_string(), option_id.to_string()));
            Ok(())
        }

        async fn shutdown(&self) -> Result<(), AdapterError> {
            lock(&self.shared.calls).shutdown += 1;
            self.shared.shutdown_notify.notify_one();
            Ok(())
        }
    }

    struct FakeFactory {
        modes: HashMap<String, FakeMode>,
        shared: Arc<FakeShared>,
        creates: AtomicUsize,
    }

    impl FakeFactory {
        fn new(modes: &[(&str, FakeMode)], shared: &Arc<FakeShared>) -> Self {
            Self {
                modes: modes
                    .iter()
                    .map(|(id, mode)| (id.to_string(), mode.clone()))
                    .collect(),
                shared: Arc::clone(shared),
                creates: AtomicUsize::new(0),
            }
        }

        fn creates(&self) -> usize {
            self.creates.load(Ordering::SeqCst)
        }
    }

    impl AdapterFactory for FakeFactory {
        fn create(&self, entry: &AgentCatalogEntry) -> Result<Arc<dyn AgentAdapter>, AdapterError> {
            let Some(mode) = self.modes.get(&entry.id).cloned() else {
                return Err(AdapterError::Unavailable);
            };
            self.creates.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(FakeAdapter {
                mode,
                shared: Arc::clone(&self.shared),
                cancel_notify: Arc::new(Notify::new()),
            }))
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        storage: Arc<StorageManager>,
        manager: AgentChatManager,
        events: Arc<Mutex<Vec<ListenAgentChatEvent>>>,
        factory: Arc<FakeFactory>,
    }

    fn rig(start_agent: &str, modes: &[(&str, FakeMode)], config: AgentChatConfig) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(StorageManager::open_at(&dir.path().join("listen.db")).unwrap());
        storage
            .create_agent_session("s1", "", &dir.path().to_string_lossy(), start_agent, 100)
            .unwrap();
        let shared = Arc::new(FakeShared::default());
        let factory = Arc::new(FakeFactory::new(modes, &shared));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let emit: EventEmitter = Arc::new(move |event| lock(&sink).push(event));
        let manager = AgentChatManager::new(
            Arc::clone(&storage),
            Arc::clone(&factory) as Arc<dyn AdapterFactory>,
            emit,
            config,
        );
        Rig {
            _dir: dir,
            storage,
            manager,
            events,
            factory,
        }
    }

    impl Rig {
        fn messages(&self) -> Vec<StoredAgentMessage> {
            self.storage.list_agent_messages("s1").unwrap()
        }

        fn emitted(&self) -> Vec<ListenAgentChatEvent> {
            lock(&self.events).clone()
        }

        async fn wait_idle(&self) {
            for _ in 0..400 {
                if !self.manager.is_running("s1") {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("turn did not finish");
        }

        async fn wait_finalized(&self, message_id: i64) -> StoredAgentMessage {
            for _ in 0..400 {
                if let Some(message) = self
                    .messages()
                    .into_iter()
                    .find(|m| m.id == message_id && m.status != MessageStatus::Streaming)
                {
                    return message;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("message {message_id} was not finalized");
        }

        async fn wait_for_event(&self, predicate: impl Fn(&AgentEvent) -> bool) -> bool {
            for _ in 0..400 {
                if self.emitted().iter().any(|event| predicate(&event.event)) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            false
        }
    }

    fn text(value: &str) -> AgentEvent {
        AgentEvent::TextDelta {
            text: value.to_string(),
        }
    }

    fn completed() -> AgentEvent {
        AgentEvent::TurnCompleted { usage: None }
    }

    #[tokio::test]
    async fn second_send_while_running_is_rejected() {
        let release = Arc::new(Notify::new());
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::Gated {
                    release: Arc::clone(&release),
                    script: vec![text("ok"), completed()],
                },
            )],
            AgentChatConfig::default(),
        );

        let outcome = rig.manager.send_message("s1", "hello", None).await.unwrap();
        assert!(rig.manager.is_running("s1"));

        // User message and streaming assistant row are persisted immediately.
        let messages = rig.messages();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, MessageRole::User);
        assert_eq!(messages[0].status, MessageStatus::Complete);
        assert_eq!(
            messages[0].blocks,
            vec![MessageBlock::Text {
                text: "hello".to_string()
            }]
        );
        assert_eq!(messages[1].id, outcome.assistant_message_id);
        assert_eq!(messages[1].status, MessageStatus::Streaming);

        let error = rig
            .manager
            .send_message("s1", "again", None)
            .await
            .unwrap_err();
        assert!(matches!(error, ChatError::AlreadyRunning(_)));
        // The rejected send never created a second adapter.
        assert_eq!(rig.factory.creates(), 1);

        release.notify_one();
        rig.wait_idle().await;
        let last = rig.messages().pop().unwrap();
        assert_eq!(last.status, MessageStatus::Complete);
        assert_eq!(
            last.blocks,
            vec![MessageBlock::Text {
                text: "ok".to_string()
            }]
        );
    }

    #[tokio::test]
    async fn full_turn_persists_blocks_native_id_and_coalesced_events() {
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::Script(vec![
                    AgentEvent::SessionNativeId {
                        native_id: "native-1".to_string(),
                    },
                    text("Hel"),
                    text("lo"),
                    AgentEvent::MessageCompleted,
                    AgentEvent::ToolCallStarted {
                        id: "tool-1".to_string(),
                        name: "Bash".to_string(),
                        input: "{\"cmd\":\"ls\"}".to_string(),
                    },
                    AgentEvent::ToolCallCompleted {
                        id: "tool-1".to_string(),
                        output: Some("ok".to_string()),
                        is_error: false,
                    },
                    text("Done"),
                    AgentEvent::TurnCompleted {
                        usage: Some(TurnUsage {
                            input_tokens: Some(10),
                            output_tokens: Some(5),
                        }),
                    },
                ]),
            )],
            AgentChatConfig::default(),
        );

        let outcome = rig
            .manager
            .send_message("s1", "Say hi", None)
            .await
            .unwrap();
        assert_eq!(outcome.agent, "claude");
        assert!(outcome.switch_message.is_none());
        rig.wait_idle().await;

        // Title comes from the first user message (D5).
        let session = rig.storage.agent_session("s1").unwrap().unwrap();
        assert_eq!(session.title, "Say hi");

        let messages = rig.messages();
        assert_eq!(messages.len(), 2);
        let assistant = &messages[1];
        assert_eq!(assistant.status, MessageStatus::Complete);
        assert_eq!(
            assistant.blocks,
            vec![
                MessageBlock::Text {
                    text: "Hello".to_string()
                },
                MessageBlock::ToolCall {
                    id: "tool-1".to_string(),
                    name: "Bash".to_string(),
                    input: "{\"cmd\":\"ls\"}".to_string(),
                    output: Some("ok".to_string()),
                    is_error: false,
                    completed: true,
                },
                MessageBlock::Text {
                    text: "Done".to_string()
                },
            ]
        );

        let handle = rig
            .storage
            .agent_native_handle("s1", "claude")
            .unwrap()
            .unwrap();
        assert_eq!(handle.native_id.as_deref(), Some("native-1"));
        assert_eq!(handle.transport, "claude-sdk");

        let events = rig.emitted();
        // TurnStarted leads the stream and carries the streaming row identity.
        assert_eq!(events[0].seq, 1);
        assert_eq!(events[0].turn_id.as_deref(), Some(outcome.turn_id.as_str()));
        assert_eq!(
            events[0].event,
            AgentEvent::TurnStarted {
                message_id: outcome.assistant_message_id,
                message_seq: outcome.assistant_message_seq,
            }
        );
        // Sequence numbers strictly increase per session.
        for pair in events.windows(2) {
            assert!(pair[1].seq > pair[0].seq);
        }
        // Two text deltas were coalesced into one "Hello" and the trailing
        // "Done" was flushed before the terminal event.
        let kinds: Vec<AgentEvent> = events.iter().map(|e| e.event.clone()).collect();
        assert_eq!(
            kinds
                .iter()
                .filter(|event| matches!(event, AgentEvent::TextDelta { .. }))
                .cloned()
                .collect::<Vec<_>>(),
            vec![text("Hello"), text("Done")]
        );
        let done = kinds.iter().position(|e| e == &text("Done")).unwrap();
        let completed_at = kinds
            .iter()
            .position(|e| matches!(e, AgentEvent::TurnCompleted { .. }))
            .unwrap();
        assert!(done < completed_at);
        assert!(kinds.contains(&AgentEvent::MessageCompleted));
        assert!(kinds.iter().any(|e| matches!(
            e,
            AgentEvent::ToolCallCompleted {
                is_error: false,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn coalesced_text_flushes_on_timer_before_turn_end() {
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::StreamThenWait(vec![text("a"), text("b")]),
            )],
            AgentChatConfig {
                coalesce_interval: Duration::from_millis(20),
                ..AgentChatConfig::default()
            },
        );

        let outcome = rig.manager.send_message("s1", "hi", None).await.unwrap();
        assert!(rig.wait_for_event(|e| e == &text("ab")).await);
        // The turn is still running: the timer flushed the batch mid-turn.
        assert!(rig.manager.is_running("s1"));

        rig.manager.close_session("s1").await;
        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert_eq!(message.status, MessageStatus::Stopped);
        assert_eq!(
            message.blocks,
            vec![MessageBlock::Text {
                text: "ab".to_string()
            }]
        );
    }

    #[tokio::test]
    async fn model_override_is_forwarded_to_the_adapter() {
        let rig = rig(
            "claude",
            &[("claude", FakeMode::Script(vec![completed()]))],
            AgentChatConfig::default(),
        );

        rig.manager
            .send_message_with_model("s1", "hi", None, Some(" sonnet "))
            .await
            .unwrap();
        rig.wait_idle().await;
        rig.manager
            .send_message_with_model("s1", "again", None, Some("   "))
            .await
            .unwrap();
        rig.wait_idle().await;

        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert_eq!(requests[0].model.as_deref(), Some("sonnet"));
        assert_eq!(requests[1].model, None);
    }

    #[tokio::test]
    async fn permission_mode_is_forwarded_to_the_adapter() {
        let rig = rig(
            "claude",
            &[("claude", FakeMode::Script(vec![completed()]))],
            AgentChatConfig::default(),
        );

        rig.manager
            .send_message_with_options(
                "s1",
                "hi",
                None,
                None,
                Some(AgentPermissionMode::FullAccess),
                Vec::new(),
            )
            .await
            .unwrap();
        rig.wait_idle().await;
        rig.manager
            .send_message_with_options("s1", "again", None, None, None, Vec::new())
            .await
            .unwrap();
        rig.wait_idle().await;

        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert_eq!(requests[0].permission_mode, Some(AgentPermissionMode::FullAccess));
        assert_eq!(requests[1].permission_mode, None);
    }

    #[tokio::test]
    async fn attachments_are_persisted_and_paths_are_appended_to_the_prompt() {
        let rig = rig(
            "claude",
            &[("claude", FakeMode::Script(vec![completed()]))],
            AgentChatConfig::default(),
        );
        let attachment = TurnAttachment {
            name: "会议纪要.md".to_string(),
            path: "/data/attachments/agent-chat/s1/uuid_会议纪要.md".to_string(),
        };

        // An attachment-only message is accepted.
        let outcome = rig
            .manager
            .send_message_with_options(
                "s1",
                "",
                None,
                None,
                None,
                vec![attachment.clone()],
            )
            .await
            .unwrap();
        rig.wait_idle().await;

        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].prompt.contains(&attachment.path));
        assert!(requests[0].prompt.contains("会议纪要.md"));

        let messages = rig.messages();
        let user = messages
            .iter()
            .find(|message| message.id == outcome.user_message.id)
            .expect("user message");
        assert_eq!(
            user.blocks,
            vec![MessageBlock::Attachment {
                name: attachment.name.clone(),
                path: attachment.path.clone(),
            }]
        );
        let session = rig.storage.agent_session("s1").unwrap().unwrap();
        assert_eq!(session.title, "会议纪要.md");

        // With text, the user's words stay first and the file list follows.
        rig.manager
            .send_message_with_options(
                "s1",
                "Summarize this",
                None,
                None,
                None,
                vec![attachment.clone()],
            )
            .await
            .unwrap();
        rig.wait_idle().await;
        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert!(requests[1].prompt.starts_with("Summarize this"));
        assert!(requests[1].prompt.contains(&attachment.path));

        // Without attachments an empty prompt is still rejected.
        assert!(rig.manager.send_message("s1", "   ", None).await.is_err());
    }

    #[tokio::test]
    async fn start_failure_finalizes_assistant_row_as_failed() {
        let rig = rig(
            "claude",
            &[("claude", FakeMode::StartFails(AdapterError::SpawnFailed))],
            AgentChatConfig::default(),
        );

        let outcome = rig.manager.send_message("s1", "hello", None).await.unwrap();
        rig.wait_idle().await;

        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert_eq!(message.status, MessageStatus::Failed);
        assert_eq!(
            message.blocks,
            vec![MessageBlock::Error {
                code: "spawnFailed".to_string()
            }]
        );
        let events = rig.emitted();
        assert!(events.iter().any(|e| e.event
            == AgentEvent::TurnFailed {
                code: "spawnFailed".to_string()
            }));
    }

    #[tokio::test]
    async fn turn_failed_event_records_error_block() {
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::Script(vec![
                    text("partial"),
                    AgentEvent::TurnFailed {
                        code: "protocolError".to_string(),
                    },
                ]),
            )],
            AgentChatConfig::default(),
        );

        let outcome = rig.manager.send_message("s1", "hello", None).await.unwrap();
        rig.wait_idle().await;

        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert_eq!(message.status, MessageStatus::Failed);
        assert_eq!(
            message.blocks,
            vec![
                MessageBlock::Text {
                    text: "partial".to_string()
                },
                MessageBlock::Error {
                    code: "protocolError".to_string()
                },
            ]
        );
        let events = rig.emitted();
        assert!(events.iter().any(|e| e.event == text("partial")));
    }

    #[tokio::test]
    async fn cancel_stops_turn_with_and_without_adapter_terminal_event() {
        for emit_stopped in [true, false] {
            let rig = rig(
                "claude",
                &[("claude", FakeMode::Cancellable { emit_stopped })],
                AgentChatConfig::default(),
            );
            let outcome = rig.manager.send_message("s1", "work", None).await.unwrap();
            rig.manager.stop_turn("s1").await.unwrap();
            rig.wait_idle().await;

            let message = rig.wait_finalized(outcome.assistant_message_id).await;
            assert_eq!(message.status, MessageStatus::Stopped);
            assert_eq!(lock(&rig.factory.shared.calls).cancelled, 1);
            let stopped_events = rig
                .emitted()
                .iter()
                .filter(|event| event.event == AgentEvent::TurnStopped)
                .count();
            assert_eq!(stopped_events, 1, "emit_stopped={emit_stopped}");
        }
    }

    #[tokio::test]
    async fn cancel_escalates_to_forced_shutdown_after_grace() {
        let rig = rig(
            "claude",
            &[("claude", FakeMode::HangUntilShutdown)],
            AgentChatConfig {
                cancel_grace: Duration::from_millis(80),
                ..AgentChatConfig::default()
            },
        );

        let outcome = rig.manager.send_message("s1", "work", None).await.unwrap();
        rig.manager.stop_turn("s1").await.unwrap();
        assert_eq!(lock(&rig.factory.shared.calls).cancelled, 1);
        // Still inside the grace window: the child has not been forced down.
        assert_eq!(lock(&rig.factory.shared.calls).shutdown, 0);

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(lock(&rig.factory.shared.calls).shutdown, 1);
        rig.wait_idle().await;
        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert_eq!(message.status, MessageStatus::Stopped);
    }

    #[tokio::test]
    async fn idle_eviction_terminates_child_and_next_turn_resumes_native_id() {
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::Script(vec![
                    AgentEvent::SessionNativeId {
                        native_id: "native-xyz".to_string(),
                    },
                    text("hi"),
                    completed(),
                ]),
            )],
            AgentChatConfig::default(),
        );

        rig.manager.send_message("s1", "first", None).await.unwrap();
        rig.wait_idle().await;

        {
            let mut sessions = rig.manager.sessions();
            let runtime = sessions.get_mut("s1").unwrap();
            runtime.last_activity = Instant::now() - Duration::from_secs(600);
        }
        rig.manager.evict_idle_at(Instant::now()).await;
        assert_eq!(lock(&rig.factory.shared.calls).shutdown, 1);
        assert!(rig.manager.sessions().is_empty());

        rig.manager
            .send_message("s1", "second", None)
            .await
            .unwrap();
        rig.wait_idle().await;
        assert_eq!(rig.factory.creates(), 2);
        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].native_id, None);
        assert_eq!(requests[1].native_id.as_deref(), Some("native-xyz"));
    }

    #[tokio::test]
    async fn close_session_denies_pending_permission_and_stops_turn() {
        let options = vec![
            PermissionOption {
                id: "allow".to_string(),
                label: "Allow".to_string(),
            },
            PermissionOption {
                id: PERMISSION_DENY_OPTION.to_string(),
                label: "Deny".to_string(),
            },
        ];
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::Permission {
                    id: "perm-1".to_string(),
                    options,
                },
            )],
            AgentChatConfig::default(),
        );

        let outcome = rig
            .manager
            .send_message("s1", "run it", None)
            .await
            .unwrap();
        assert!(
            rig.wait_for_event(
                |e| matches!(e, AgentEvent::PermissionRequested { id, .. } if id == "perm-1")
            )
            .await
        );

        rig.manager.close_session("s1").await;
        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert_eq!(message.status, MessageStatus::Stopped);
        assert_eq!(
            lock(&rig.factory.shared.calls).answered,
            vec![("perm-1".to_string(), "deny".to_string())]
        );
        assert_eq!(lock(&rig.factory.shared.calls).cancelled, 1);
        assert!(lock(&rig.factory.shared.calls).shutdown >= 1);
        assert!(matches!(
            &message.blocks[0],
            MessageBlock::Permission {
                resolution: Some(option),
                ..
            } if option == PERMISSION_DENY_OPTION
        ));
        // No permission is left pending once the session is closed.
        assert!(!rig.manager.is_running("s1"));
        let events = rig.emitted();
        assert!(events.iter().any(|e| e.event
            == AgentEvent::PermissionResolved {
                id: "perm-1".to_string(),
                option_id: PERMISSION_DENY_OPTION.to_string(),
            }));
        assert!(events.iter().any(|e| e.event == AgentEvent::TurnStopped));
    }

    #[tokio::test]
    async fn answer_permission_routes_to_adapter_and_resolves_block() {
        let options = vec![
            PermissionOption {
                id: "allow".to_string(),
                label: "Allow".to_string(),
            },
            PermissionOption {
                id: PERMISSION_DENY_OPTION.to_string(),
                label: "Deny".to_string(),
            },
        ];
        let rig = rig(
            "claude",
            &[(
                "claude",
                FakeMode::Permission {
                    id: "perm-1".to_string(),
                    options,
                },
            )],
            AgentChatConfig::default(),
        );

        let outcome = rig
            .manager
            .send_message("s1", "run it", None)
            .await
            .unwrap();
        assert!(
            rig.wait_for_event(
                |e| matches!(e, AgentEvent::PermissionRequested { id, .. } if id == "perm-1")
            )
            .await
        );

        let missing = rig
            .manager
            .answer_permission("s1", "unknown", "allow")
            .await
            .unwrap_err();
        assert!(matches!(missing, ChatError::PermissionNotFound(_)));

        rig.manager
            .answer_permission("s1", "perm-1", "allow")
            .await
            .unwrap();
        assert_eq!(
            lock(&rig.factory.shared.calls).answered,
            vec![("perm-1".to_string(), "allow".to_string())]
        );
        assert!(
            rig.wait_for_event(|e| e
                == &AgentEvent::PermissionResolved {
                    id: "perm-1".to_string(),
                    option_id: "allow".to_string(),
                })
            .await
        );

        rig.manager.close_session("s1").await;
        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert!(matches!(
            &message.blocks[0],
            MessageBlock::Permission {
                resolution: Some(option),
                ..
            } if option == "allow"
        ));
        // The answered request is no longer pending, so closing does not deny it.
        assert_eq!(
            lock(&rig.factory.shared.calls).answered,
            vec![("perm-1".to_string(), "allow".to_string())]
        );
    }

    #[tokio::test]
    async fn switch_persists_boundary_and_resumes_each_agents_native_session() {
        let claude_script = vec![
            AgentEvent::SessionNativeId {
                native_id: "claude-native".to_string(),
            },
            completed(),
        ];
        let codex_script = vec![
            AgentEvent::SessionNativeId {
                native_id: "codex-native".to_string(),
            },
            completed(),
        ];
        let rig = rig(
            "codex",
            &[
                ("claude", FakeMode::Script(claude_script)),
                ("codex", FakeMode::Script(codex_script)),
            ],
            AgentChatConfig::default(),
        );

        let first = rig
            .manager
            .send_message("s1", "first", Some("claude"))
            .await
            .unwrap();
        assert_eq!(first.agent, "claude");
        let switch = first.switch_message.unwrap();
        assert_eq!(
            switch.blocks,
            vec![MessageBlock::Switch {
                from_agent: Some("codex".to_string()),
                to_agent: "claude".to_string(),
                resumed: false,
                handoff: false,
            }]
        );
        rig.wait_idle().await;

        let second = rig
            .manager
            .send_message("s1", "second", Some("codex"))
            .await
            .unwrap();
        let switch = second.switch_message.unwrap();
        assert_eq!(
            switch.blocks,
            vec![MessageBlock::Switch {
                from_agent: Some("claude".to_string()),
                to_agent: "codex".to_string(),
                resumed: false,
                handoff: true,
            }]
        );
        rig.wait_idle().await;

        let third = rig
            .manager
            .send_message("s1", "third", Some("claude"))
            .await
            .unwrap();
        let switch = third.switch_message.unwrap();
        assert_eq!(
            switch.blocks,
            vec![MessageBlock::Switch {
                from_agent: Some("codex".to_string()),
                to_agent: "claude".to_string(),
                resumed: true,
                handoff: false,
            }]
        );
        rig.wait_idle().await;

        // Without an explicit agent the last used one serves the conversation.
        let fourth = rig
            .manager
            .send_message("s1", "fourth", None)
            .await
            .unwrap();
        assert_eq!(fourth.agent, "claude");
        assert!(fourth.switch_message.is_none());
        rig.wait_idle().await;

        // switch + user + assistant for the first three turns, user + assistant
        // for the fourth.
        assert_eq!(rig.messages().len(), 11);
        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].native_id, None);
        assert_eq!(requests[1].native_id, None);
        assert_eq!(requests[2].native_id.as_deref(), Some("claude-native"));
        assert_eq!(requests[3].native_id.as_deref(), Some("claude-native"));
        // The fresh switch carries prior context; the resumed switch does not.
        assert_eq!(requests[0].prompt, "first");
        assert!(requests[1].prompt.contains("Conversation context carried over"));
        assert!(requests[1].prompt.contains("first"));
        assert!(requests[1].prompt.ends_with("second"));
        assert_eq!(requests[2].prompt, "third");
    }

    #[tokio::test]
    async fn fresh_switch_handoff_is_consumed_after_reply() {
        let rig = rig(
            "claude",
            &[
                (
                    "claude",
                    FakeMode::Script(vec![text("claude answer"), completed()]),
                ),
                (
                    "codex",
                    FakeMode::Script(vec![
                        AgentEvent::SessionNativeId {
                            native_id: "codex-native".to_string(),
                        },
                        text("codex answer"),
                        completed(),
                    ]),
                ),
            ],
            AgentChatConfig::default(),
        );

        rig.manager
            .send_message("s1", "first request", None)
            .await
            .unwrap();
        rig.wait_idle().await;

        let switched = rig
            .manager
            .send_message("s1", "continue on codex", Some("codex"))
            .await
            .unwrap();
        let switch = switched.switch_message.unwrap();
        assert!(matches!(
            &switch.blocks[0],
            MessageBlock::Switch {
                resumed: false,
                handoff: true,
                ..
            }
        ));
        rig.wait_idle().await;

        rig.manager
            .send_message("s1", "follow up", Some("codex"))
            .await
            .unwrap();
        rig.wait_idle().await;

        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert!(requests[1].prompt.contains("Conversation context carried over"));
        assert!(requests[1].prompt.contains("first request"));
        assert!(requests[1].prompt.ends_with("continue on codex"));
        assert_eq!(requests[2].prompt, "follow up");

        // The stored user message keeps only what the user typed.
        let stored = rig
            .messages()
            .into_iter()
            .find(|message| {
                message.role == MessageRole::User
                    && matches!(
                        message.blocks.as_slice(),
                        [MessageBlock::Text { text }] if text == "continue on codex"
                    )
            })
            .expect("stored switch user message");
        assert_eq!(
            stored.blocks,
            vec![MessageBlock::Text {
                text: "continue on codex".to_string()
            }]
        );
    }

    #[tokio::test]
    async fn failed_fresh_switch_retries_handoff_on_next_send() {
        let rig = rig(
            "claude",
            &[
                (
                    "claude",
                    FakeMode::Script(vec![text("claude answer"), completed()]),
                ),
                (
                    "codex",
                    FakeMode::Script(vec![AgentEvent::TurnFailed {
                        code: "protocolError".to_string(),
                    }]),
                ),
            ],
            AgentChatConfig::default(),
        );

        rig.manager
            .send_message("s1", "first request", None)
            .await
            .unwrap();
        rig.wait_idle().await;

        rig.manager
            .send_message("s1", "continue", Some("codex"))
            .await
            .unwrap();
        rig.wait_idle().await;

        let retry = rig
            .manager
            .send_message("s1", "retry", Some("codex"))
            .await
            .unwrap();
        assert!(retry.switch_message.is_none());
        rig.wait_idle().await;

        let requests = lock(&rig.factory.shared.calls).requests.clone();
        assert!(requests[1].prompt.contains("first request"));
        assert!(requests[2].prompt.contains("first request"));
        assert!(requests[2].prompt.ends_with("retry"));
    }

    #[tokio::test]
    async fn shutdown_all_terminates_every_runtime() {
        let rig = rig(
            "claude",
            &[("claude", FakeMode::HangUntilShutdown)],
            AgentChatConfig::default(),
        );

        let outcome = rig.manager.send_message("s1", "work", None).await.unwrap();
        assert!(rig.manager.is_running("s1"));
        rig.manager.shutdown_all().await;
        let message = rig.wait_finalized(outcome.assistant_message_id).await;
        assert_eq!(message.status, MessageStatus::Stopped);
        assert!(lock(&rig.factory.shared.calls).shutdown >= 1);
        assert!(rig.manager.sessions().is_empty());
        assert!(rig
            .emitted()
            .iter()
            .any(|event| event.event == AgentEvent::TurnStopped));
    }

    #[tokio::test]
    async fn startup_sweep_finalizes_orphaned_streaming_rows() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(StorageManager::open_at(&dir.path().join("listen.db")).unwrap());
        storage
            .create_agent_session("s1", "Old", &dir.path().to_string_lossy(), "claude", 100)
            .unwrap();
        let assistant = storage
            .append_agent_message(NewAgentMessage {
                session_id: "s1".to_string(),
                turn_id: Some("t1".to_string()),
                agent: "claude".to_string(),
                role: MessageRole::Assistant,
                blocks: Vec::new(),
                status: MessageStatus::Streaming,
                created_at: 101,
            })
            .unwrap();
        assert_eq!(assistant.status, MessageStatus::Streaming);

        let shared = Arc::new(FakeShared::default());
        let factory = Arc::new(FakeFactory::new(&[], &shared));
        let _manager = AgentChatManager::new(
            Arc::clone(&storage),
            factory as Arc<dyn AdapterFactory>,
            Arc::new(|_| {}),
            AgentChatConfig::default(),
        );
        let rows = storage.list_agent_messages("s1").unwrap();
        assert_eq!(rows[0].status, MessageStatus::Failed);
    }
}
