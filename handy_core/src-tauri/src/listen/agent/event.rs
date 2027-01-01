//! Normalized agent chat event model and the adapter contract (design D2).
//!
//! Every protocol adapter translates its own frames into [`AgentEvent`], so
//! the manager, persistence and transcript UI stay protocol-agnostic. Unknown
//! protocol frames are dropped by the adapters, never surfaced as fatal.

use std::any::Any;
use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::sync::mpsc::UnboundedSender;

use super::catalog::AgentPermissionMode;

/// Option id every adapter must accept to deny a permission request. The
/// manager uses it when a session is closed or deleted while a request is
/// still pending (design D10).
pub const PERMISSION_DENY_OPTION: &str = "deny";

/// One option a permission request offers the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    /// Stable id the adapter maps back to its protocol decision.
    pub id: String,
    /// Human-readable label for the option.
    pub label: String,
}

/// One local file attached to a user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TurnAttachment {
    /// Display name shown in the transcript and given to the agent.
    pub name: String,
    /// Absolute local path to the saved copy.
    pub path: String,
}

/// Token usage reported at turn end when the protocol exposes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// Ordered typed block inside one persisted message row (design D5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum MessageBlock {
    /// Plain text: a user prompt or assistant prose.
    #[serde(rename_all = "camelCase")]
    Text { text: String },
    /// One tool invocation and, once known, its output.
    #[serde(rename_all = "camelCase")]
    ToolCall {
        id: String,
        name: String,
        /// Raw JSON arguments as the protocol delivered them.
        input: String,
        /// Raw output text; `None` while the call is still running.
        output: Option<String>,
        is_error: bool,
        completed: bool,
    },
    /// A permission request raised by the agent plus the user's answer.
    #[serde(rename_all = "camelCase")]
    Permission {
        id: String,
        title: String,
        detail: String,
        options: Vec<PermissionOption>,
        /// Chosen option id; `None` while the request is pending.
        resolution: Option<String>,
    },
    /// An actionable turn failure, rendered from a localized code.
    #[serde(rename_all = "camelCase")]
    Error { code: String },
    /// A code-rendered notice about the run (e.g. conservative mode).
    #[serde(rename_all = "camelCase")]
    Notice { code: String },
    /// A local file the user attached to a user message.
    #[serde(rename_all = "camelCase")]
    Attachment { name: String, path: String },
    /// Agent switch boundary placed before the next user prompt (design D6).
    #[serde(rename_all = "camelCase")]
    Switch {
        from_agent: Option<String>,
        to_agent: String,
        /// Whether the target agent resumed its own native session.
        resumed: bool,
        /// Whether prior conversation context was handed to a fresh agent.
        #[serde(default)]
        handoff: bool,
    },
}

/// Role of one persisted message row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MessageRole {
    User,
    Assistant,
}

impl MessageRole {
    /// Value stored in `agent_messages.role`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    /// Parses the stored `role` column; unknown values fall back to assistant
    /// so a corrupted row never breaks a transcript read.
    pub(crate) fn from_db(raw: &str) -> Self {
        match raw {
            "user" => Self::User,
            _ => Self::Assistant,
        }
    }
}

/// Lifecycle state of one persisted message row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum MessageStatus {
    Streaming,
    Complete,
    Stopped,
    Failed,
}

impl MessageStatus {
    /// Value stored in `agent_messages.status`.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Streaming => "streaming",
            Self::Complete => "complete",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    /// Parses the stored `status` column; unknown values fall back to failed
    /// so a corrupted row never renders as still streaming.
    pub(crate) fn from_db(raw: &str) -> Self {
        match raw {
            "streaming" => Self::Streaming,
            "complete" => Self::Complete,
            "stopped" => Self::Stopped,
            _ => Self::Failed,
        }
    }
}

/// Normalized event emitted by an adapter for one turn (design D2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AgentEvent {
    /// The adapter learned the native session id used for later resumes.
    #[serde(rename_all = "camelCase")]
    SessionNativeId { native_id: String },
    /// A turn started; carries the streaming assistant row created for it so
    /// a reloaded webview can still attach deltas to the right row.
    #[serde(rename_all = "camelCase")]
    TurnStarted { message_id: i64, message_seq: i64 },
    /// Incremental assistant text.
    #[serde(rename_all = "camelCase")]
    TextDelta { text: String },
    /// The current assistant text block ended; later deltas start a new block.
    MessageCompleted,
    /// A tool invocation started.
    #[serde(rename_all = "camelCase")]
    ToolCallStarted {
        id: String,
        name: String,
        input: String,
    },
    /// A tool invocation finished.
    #[serde(rename_all = "camelCase")]
    ToolCallCompleted {
        id: String,
        output: Option<String>,
        is_error: bool,
    },
    /// The agent asked the user to allow or deny an action.
    #[serde(rename_all = "camelCase")]
    PermissionRequested {
        id: String,
        title: String,
        detail: String,
        options: Vec<PermissionOption>,
    },
    /// A permission request was answered.
    #[serde(rename_all = "camelCase")]
    PermissionResolved { id: String, option_id: String },
    /// The turn completed normally, with usage when the protocol reported it.
    #[serde(rename_all = "camelCase")]
    TurnCompleted { usage: Option<TurnUsage> },
    /// The turn failed; `code` is a stable, actionable category.
    #[serde(rename_all = "camelCase")]
    TurnFailed { code: String },
    /// The turn was stopped by the user.
    TurnStopped,
    /// The protocol child process exited.
    #[serde(rename_all = "camelCase")]
    ProcessExited { code: Option<i32> },
    /// The transcript should show a code-rendered notice.
    #[serde(rename_all = "camelCase")]
    Notice { code: String },
}

/// Event pushed to the webview for one normalized agent event (design D1).
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
pub struct ListenAgentChatEvent {
    /// Conversation the event belongs to.
    pub session_id: String,
    /// Turn the event belongs to, when it is scoped to one.
    pub turn_id: Option<String>,
    /// Per-session monotonic event counter.
    pub seq: u64,
    /// Normalized payload.
    pub event: AgentEvent,
}

/// Input for one turn handed to an adapter.
#[derive(Debug, Clone)]
pub struct TurnRequest {
    /// Conversation the turn belongs to.
    pub session_id: String,
    /// Turn identifier generated by the manager.
    pub turn_id: String,
    /// User-submitted prompt, delivered over the child's stdin (design D10).
    pub prompt: String,
    /// Conversation working directory.
    pub cwd: PathBuf,
    /// Native session id to resume, when the conversation already has one.
    pub native_id: Option<String>,
    /// Model to run this turn with; `None` keeps the agent's default.
    pub model: Option<String>,
    /// Permission mode for this turn; `None` uses [`AgentPermissionMode::Ask`].
    pub permission_mode: Option<AgentPermissionMode>,
}

/// Failure categories an adapter reports; never carries message bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterError {
    /// The agent CLI is not installed.
    Unavailable,
    /// The protocol child could not be started.
    SpawnFailed,
    /// The adapter is not running a turn that can be cancelled.
    NotRunning,
    /// No pending permission request matches the id.
    PermissionNotFound,
    /// The protocol rejected a request or closed unexpectedly.
    Protocol,
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "agent CLI unavailable",
            Self::SpawnFailed => "failed to start agent process",
            Self::NotRunning => "no active turn",
            Self::PermissionNotFound => "permission request not found",
            Self::Protocol => "agent protocol error",
        })
    }
}

impl std::error::Error for AdapterError {}

/// Per-session contract every protocol adapter implements (design D2).
/// `Any` lets the routing tests assert the adapter built for a transport.
#[async_trait]
pub trait AgentAdapter: Send + Sync + Any {
    /// Run one turn, streaming normalized events on `events`. Resolves when
    /// the turn ends or its protocol stream closes, not when a pending
    /// permission is still waiting to be answered.
    async fn start_turn(
        &self,
        request: TurnRequest,
        events: UnboundedSender<AgentEvent>,
    ) -> Result<(), AdapterError>;

    /// Ask the protocol to stop the active turn.
    async fn cancel_turn(&self) -> Result<(), AdapterError>;

    /// Deliver the user's answer to a pending permission request; adapters
    /// must accept [`PERMISSION_DENY_OPTION`] as a deny.
    async fn answer_permission(
        &self,
        permission_id: &str,
        option_id: &str,
    ) -> Result<(), AdapterError>;

    /// Terminate any child process this adapter owns; quick and best-effort.
    async fn shutdown(&self) -> Result<(), AdapterError>;
}
