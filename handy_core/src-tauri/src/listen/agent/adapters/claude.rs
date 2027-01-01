//! Claude Code adapter: one print-mode process per turn (design D3).
//!
//! Frames follow `--output-format stream-json`; text streams through
//! `stream_event` deltas when the CLI supports `--include-partial-messages`,
//! and `assistant` / `user` frames carry complete message content and tool
//! results. Unknown frames are ignored so newer CLIs do not break older
//! builds. The turn's permission mode maps to `--permission-mode` (or
//! `--dangerously-skip-permissions` for full access); print mode cannot ask
//! mid-turn, so the transcript shows a notice unless full access is selected.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Child;
use tokio::sync::mpsc::UnboundedSender;

use super::build_command;
use crate::listen::agent::catalog::{AgentCatalogEntry, AgentModelOption, AgentPermissionMode};
use crate::listen::agent::event::{AdapterError, AgentAdapter, AgentEvent, TurnRequest, TurnUsage};

/// Grace period for the CLI to exit on its own after its result frame.
const CHILD_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Whole-turn budget for one correction request; the queue treats a timeout
/// like any other failure (KeepCurrent), so the loop never stalls on a CLI.
const CORRECTION_TIMEOUT: Duration = Duration::from_secs(120);

/// Notice code rendered by the transcript for the conservative mode.
pub const NOTICE_CONSERVATIVE_PERMISSIONS: &str = "conservativePermissions";

/// Model aliases accepted by `claude --model` (verified against CLI 2.1.267:
/// `sonnet`, `opus`, `fable`, `haiku`; the CLI default is Sonnet).
pub fn list_models() -> Vec<AgentModelOption> {
    [
        ("sonnet", "Sonnet", true),
        ("opus", "Opus", false),
        ("fable", "Fable", false),
        ("haiku", "Haiku", false),
    ]
    .into_iter()
    .map(|(id, label, is_default)| AgentModelOption {
        id: id.to_string(),
        label: label.to_string(),
        description: None,
        is_default,
    })
    .collect()
}

/// CLI flags for one turn's permission mode, matching Orca's Claude mapping:
/// full access uses the owned bypass flag, the rest pass a permission mode.
fn permission_args(mode: Option<AgentPermissionMode>) -> Vec<&'static str> {
    match mode.unwrap_or(AgentPermissionMode::Ask) {
        AgentPermissionMode::Ask => vec!["--permission-mode", "default"],
        AgentPermissionMode::AcceptEdits => vec!["--permission-mode", "acceptEdits"],
        AgentPermissionMode::Auto => vec!["--permission-mode", "auto"],
        AgentPermissionMode::FullAccess => vec!["--dangerously-skip-permissions"],
    }
}

/// Extra print-mode flags that isolate one correction turn (task 3.3),
/// verified against CLI 2.1.267 with a probe harness (task 3.3d):
/// `--tools ""` disables every built-in tool and makes the CLI ignore
/// user/project/local settings files, so neither chat history nor hook
/// callbacks leak into the request; `--strict-mcp-config` only takes effect
/// together with an explicit `--mcp-config`, so an empty one is passed to
/// block the top-level `mcpServers` from `~/.claude.json` (passing
/// `--strict-mcp-config` alone still connects them); `--settings` disables
/// the user hooks that would otherwise fire. The net effect, observed in the
/// init frame: zero built-in tools and zero MCP connections.
fn correction_extra_args() -> Vec<&'static str> {
    vec![
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--permission-mode",
        "default",
    ]
}

/// Runs one isolated correction turn (task 3.3): a fresh print-mode process
/// with tools, MCP and interactive approvals disabled. The answer is the
/// `result` string of the terminal `result` frame; any other shape is a
/// protocol error, and the whole turn is bounded by [`CORRECTION_TIMEOUT`].
pub(super) async fn run_correction(
    entry: &AgentCatalogEntry,
    prompt: &str,
    cwd: &std::path::Path,
) -> Result<String, AdapterError> {
    let mut command = build_command(entry, &correction_extra_args())?;
    command.current_dir(cwd);
    let mut child = command.spawn().map_err(|_| AdapterError::SpawnFailed)?;
    let mut stdin = child.stdin.take().ok_or(AdapterError::SpawnFailed)?;
    let stdout = child.stdout.take().ok_or(AdapterError::SpawnFailed)?;

    let work = async {
        // Print mode reads the prompt from stdin until EOF (design D10).
        if stdin.write_all(prompt.as_bytes()).await.is_err()
            || stdin.shutdown().await.is_err()
        {
            return Err(AdapterError::Protocol);
        }
        drop(stdin);

        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(frame) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if frame.get("type").and_then(Value::as_str) != Some("result") {
                continue;
            }
            let is_error = frame
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let subtype = frame.get("subtype").and_then(Value::as_str).unwrap_or("");
            if is_error || subtype != "success" {
                return Err(AdapterError::Protocol);
            }
            return frame
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or(AdapterError::Protocol);
        }
        // The stream closed without a result frame.
        Err(AdapterError::Protocol)
    };

    let outcome = tokio::time::timeout(CORRECTION_TIMEOUT, work).await;
    // Reap the child on every path, including the timeout branch.
    let _ = child.start_kill();
    let _ = child.wait().await;
    outcome.unwrap_or(Err(AdapterError::Protocol))
}

pub struct ClaudeAdapter {
    entry: AgentCatalogEntry,
    /// Child of the running turn; `None` outside a turn.
    child: tokio::sync::Mutex<Option<Child>>,
    cancelled: AtomicBool,
}

impl ClaudeAdapter {
    pub fn new(entry: AgentCatalogEntry) -> Self {
        Self {
            entry,
            child: tokio::sync::Mutex::new(None),
            cancelled: AtomicBool::new(false),
        }
    }

    /// Force-terminates the running turn's child and reaps it.
    async fn kill_child(&self) {
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }

    /// Waits for the child to exit after the turn ended, killing it if it
    /// lingers.
    async fn reap_child(&self) {
        let child = self.child.lock().await.take();
        let Some(mut child) = child else {
            return;
        };
        if tokio::time::timeout(CHILD_EXIT_TIMEOUT, child.wait())
            .await
            .is_err()
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
}

#[async_trait]
impl AgentAdapter for ClaudeAdapter {
    async fn start_turn(
        &self,
        request: TurnRequest,
        events: UnboundedSender<AgentEvent>,
    ) -> Result<(), AdapterError> {
        self.cancelled.store(false, Ordering::SeqCst);
        // `--resume` resumes the conversation's native session; permission
        // flags come from the turn's selected mode.
        let mut extra: Vec<String> = vec!["--include-partial-messages".to_string()];
        if let Some(native_id) = &request.native_id {
            extra.push("--resume".to_string());
            extra.push(native_id.clone());
        }
        if let Some(model) = request
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            extra.push("--model".to_string());
            extra.push(model.to_string());
        }
        extra.extend(
            permission_args(request.permission_mode)
                .into_iter()
                .map(str::to_string),
        );
        let extra_refs: Vec<&str> = extra.iter().map(String::as_str).collect();

        let mut command = build_command(&self.entry, &extra_refs)?;
        command.current_dir(&request.cwd);
        let mut child = command.spawn().map_err(|_| AdapterError::SpawnFailed)?;
        let mut stdin = child.stdin.take().ok_or(AdapterError::SpawnFailed)?;
        let stdout = child.stdout.take().ok_or(AdapterError::SpawnFailed)?;
        *self.child.lock().await = Some(child);

        // Print mode reads the prompt from stdin until EOF (design D10).
        if stdin.write_all(request.prompt.as_bytes()).await.is_err()
            || stdin.shutdown().await.is_err()
        {
            drop(stdin);
            self.kill_child().await;
            return Err(AdapterError::Protocol);
        }
        drop(stdin);

        if request.permission_mode != Some(AgentPermissionMode::FullAccess) {
            let _ = events.send(AgentEvent::Notice {
                code: NOTICE_CONSERVATIVE_PERMISSIONS.to_string(),
            });
        }

        let mut state = FrameState::default();
        let mut terminal_sent = false;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(frame) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            for event in translate_frame(&frame, &mut state) {
                if matches!(
                    event,
                    AgentEvent::TurnCompleted { .. } | AgentEvent::TurnFailed { .. }
                ) {
                    terminal_sent = true;
                }
                let _ = events.send(event);
            }
            if terminal_sent {
                break;
            }
        }

        if !terminal_sent {
            if self.cancelled.load(Ordering::SeqCst) {
                let _ = events.send(AgentEvent::TurnStopped);
            } else {
                let _ = events.send(AgentEvent::ProcessExited { code: None });
                let _ = events.send(AgentEvent::TurnFailed {
                    code: "processExited".to_string(),
                });
            }
        }
        self.reap_child().await;
        Ok(())
    }

    async fn cancel_turn(&self) -> Result<(), AdapterError> {
        let mut child = self.child.lock().await;
        let Some(child) = child.as_mut() else {
            return Err(AdapterError::NotRunning);
        };
        self.cancelled.store(true, Ordering::SeqCst);
        child.start_kill().map_err(|_| AdapterError::Protocol)?;
        Ok(())
    }

    async fn answer_permission(
        &self,
        _permission_id: &str,
        _option_id: &str,
    ) -> Result<(), AdapterError> {
        // The conservative mode never raises permission requests.
        Err(AdapterError::PermissionNotFound)
    }

    async fn shutdown(&self) -> Result<(), AdapterError> {
        self.kill_child().await;
        Ok(())
    }
}

/// Per-turn translation state across frames.
#[derive(Debug, Default)]
pub(super) struct FrameState {
    /// The native session id was already reported for this turn.
    native_id_sent: bool,
    /// Text deltas were streamed since the last `assistant` frame, so the
    /// frame's full text must not be emitted again.
    streamed_text: bool,
}

/// Translates one Claude stream-json frame into normalized events. Unknown
/// frames and content blocks produce no events.
pub(super) fn translate_frame(frame: &Value, state: &mut FrameState) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    match frame
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "system" => {
            // The resume id is the `session_id` of the `init` frame.
            if frame.get("subtype").and_then(Value::as_str) == Some("init") {
                if let Some(session_id) = frame.get("session_id").and_then(Value::as_str) {
                    if !state.native_id_sent && !session_id.is_empty() {
                        state.native_id_sent = true;
                        events.push(AgentEvent::SessionNativeId {
                            native_id: session_id.to_string(),
                        });
                    }
                }
            }
        }
        "stream_event" => {
            if let Some(delta) = frame.pointer("/event/delta") {
                if frame
                    .pointer("/event/type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind == "content_block_delta" || kind == "message_delta")
                {
                    if delta.get("type").and_then(Value::as_str) == Some("text_delta") {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                state.streamed_text = true;
                                events.push(AgentEvent::TextDelta {
                                    text: text.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }
        "assistant" => {
            let mut emitted_text = state.streamed_text;
            if let Some(content) = frame.pointer("/message/content").and_then(Value::as_array) {
                for item in content {
                    match item.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if state.streamed_text {
                                // Already streamed as deltas; only close it.
                                emitted_text = true;
                            } else if let Some(text) = item.get("text").and_then(Value::as_str) {
                                if !text.is_empty() {
                                    events.push(AgentEvent::TextDelta {
                                        text: text.to_string(),
                                    });
                                    emitted_text = true;
                                }
                            }
                        }
                        Some("tool_use") => {
                            let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                            let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                            if !id.is_empty() && !name.is_empty() {
                                let input = item
                                    .get("input")
                                    .map(super::compact_json)
                                    .unwrap_or_else(|| "{}".to_string());
                                events.push(AgentEvent::ToolCallStarted {
                                    id: id.to_string(),
                                    name: name.to_string(),
                                    input,
                                });
                            }
                        }
                        // Thinking and other blocks are not rendered.
                        _ => {}
                    }
                }
            }
            if emitted_text {
                events.push(AgentEvent::MessageCompleted);
            }
            state.streamed_text = false;
        }
        "user" => {
            if let Some(content) = frame.pointer("/message/content").and_then(Value::as_array) {
                for item in content {
                    if item.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let id = item
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if id.is_empty() {
                        continue;
                    }
                    let is_error = item
                        .get("is_error")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    events.push(AgentEvent::ToolCallCompleted {
                        id: id.to_string(),
                        output: tool_result_text(item.get("content")),
                        is_error,
                    });
                }
            }
        }
        "result" => {
            let is_error = frame
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let subtype = frame.get("subtype").and_then(Value::as_str).unwrap_or("");
            if is_error || subtype != "success" {
                let status = frame.get("api_error_status").and_then(Value::as_u64);
                events.push(AgentEvent::TurnFailed {
                    code: failure_code(status).to_string(),
                });
            } else {
                let usage = frame.get("usage").map(|usage| TurnUsage {
                    input_tokens: usage.get("input_tokens").and_then(Value::as_u64),
                    output_tokens: usage.get("output_tokens").and_then(Value::as_u64),
                });
                events.push(AgentEvent::TurnCompleted { usage });
            }
        }
        _ => {}
    }
    events
}

/// Extracts tool result text from a string content or an array of text blocks.
fn tool_result_text(content: Option<&Value>) -> Option<String> {
    match content {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Array(items)) => {
            let parts: Vec<&str> = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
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

/// Maps a failed result to an actionable transcript error code without
/// echoing CLI output.
fn failure_code(api_error_status: Option<u64>) -> &'static str {
    match api_error_status {
        Some(401) | Some(403) => "authFailed",
        Some(429) => "rateLimited",
        _ => "turnFailed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames() -> Vec<Value> {
        vec![
            serde_json::json!({
                "type": "system",
                "subtype": "hook_started",
                "hook_id": "h1"
            }),
            serde_json::json!({
                "type": "system",
                "subtype": "init",
                "cwd": "/tmp",
                "session_id": "native-1",
                "tools": ["Bash"],
                "model": "claude",
                "permissionMode": "default",
                "claude_code_version": "2.1.267"
            }),
            serde_json::json!({
                "type": "system",
                "subtype": "status",
                "status": "requesting"
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": "Hel"}
                }
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {
                    "type": "content_block_delta",
                    "index": 0,
                    "delta": {"type": "text_delta", "text": "lo"}
                }
            }),
            serde_json::json!({
                "type": "stream_event",
                "event": {"type": "content_block_start", "index": 0}
            }),
            serde_json::json!({
                "type": "assistant",
                "session_id": "native-1",
                "message": {
                    "content": [
                        {"type": "thinking", "thinking": "hmm"},
                        {"type": "text", "text": "Hello"}
                    ]
                }
            }),
            serde_json::json!({
                "type": "assistant",
                "message": {
                    "content": [
                        {"type": "tool_use", "id": "tool-1", "name": "Bash", "input": {"cmd": "ls"}}
                    ]
                }
            }),
            serde_json::json!({
                "type": "user",
                "message": {
                    "content": [
                        {"type": "tool_result", "tool_use_id": "tool-1", "is_error": false,
                         "content": [{"type": "text", "text": "a.txt"}]}
                    ]
                }
            }),
            serde_json::json!({
                "type": "assistant",
                "message": {"content": [{"type": "text", "text": "Done"}]}
            }),
            serde_json::json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": "Done",
                "usage": {"input_tokens": 12, "output_tokens": 7}
            }),
        ]
    }

    #[test]
    fn translates_captured_frame_sequence() {
        let mut state = FrameState::default();
        let mut events = Vec::new();
        for frame in frames() {
            events.extend(translate_frame(&frame, &mut state));
        }

        // The init frame reports the resume id once; other system frames are
        // ignored.
        let native_ids: Vec<&AgentEvent> = events
            .iter()
            .filter(|event| matches!(event, AgentEvent::SessionNativeId { .. }))
            .collect();
        assert_eq!(
            native_ids,
            vec![&AgentEvent::SessionNativeId {
                native_id: "native-1".to_string()
            }]
        );

        // Streamed deltas are kept; the assistant frame with the same text
        // only closes the message.
        let text_deltas: Vec<String> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TextDelta { text } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(text_deltas, vec!["Hel", "lo", "Done"]);

        let completed = events
            .iter()
            .filter(|event| **event == AgentEvent::MessageCompleted)
            .count();
        assert_eq!(completed, 2);

        assert!(events.contains(&AgentEvent::ToolCallStarted {
            id: "tool-1".to_string(),
            name: "Bash".to_string(),
            input: "{\"cmd\":\"ls\"}".to_string(),
        }));
        assert!(events.contains(&AgentEvent::ToolCallCompleted {
            id: "tool-1".to_string(),
            output: Some("a.txt".to_string()),
            is_error: false,
        }));
        assert_eq!(
            events.last().unwrap(),
            &AgentEvent::TurnCompleted {
                usage: Some(TurnUsage {
                    input_tokens: Some(12),
                    output_tokens: Some(7),
                }),
            }
        );
    }

    #[test]
    fn lists_model_aliases_with_sonnet_as_default() {
        let models = list_models();
        assert_eq!(models.len(), 4);
        assert_eq!(models.iter().filter(|model| model.is_default).count(), 1);
        assert_eq!(models[0].id, "sonnet");
        assert!(models[0].is_default);
        for alias in ["opus", "fable", "haiku"] {
            assert!(models.iter().any(|model| model.id == alias));
        }
    }

    #[test]
    fn maps_permission_modes_to_cli_flags() {
        assert_eq!(permission_args(None), vec!["--permission-mode", "default"]);
        assert_eq!(
            permission_args(Some(AgentPermissionMode::Ask)),
            vec!["--permission-mode", "default"]
        );
        assert_eq!(
            permission_args(Some(AgentPermissionMode::AcceptEdits)),
            vec!["--permission-mode", "acceptEdits"]
        );
        assert_eq!(
            permission_args(Some(AgentPermissionMode::Auto)),
            vec!["--permission-mode", "auto"]
        );
        assert_eq!(
            permission_args(Some(AgentPermissionMode::FullAccess)),
            vec!["--dangerously-skip-permissions"]
        );
    }

    #[test]
    fn assistant_text_is_emitted_when_no_deltas_arrive() {
        let mut state = FrameState::default();
        let frame = serde_json::json!({
            "type": "assistant",
            "message": {"content": [{"type": "text", "text": "Plain"}]}
        });
        assert_eq!(
            translate_frame(&frame, &mut state),
            vec![
                AgentEvent::TextDelta {
                    text: "Plain".to_string()
                },
                AgentEvent::MessageCompleted
            ]
        );
        assert!(!state.streamed_text);
    }

    #[test]
    fn unknown_and_malformed_frames_are_ignored() {
        let mut state = FrameState::default();
        assert!(translate_frame(&serde_json::json!({"type": "mystery"}), &mut state).is_empty());
        assert!(translate_frame(&serde_json::json!({}), &mut state).is_empty());
        assert!(translate_frame(
            &serde_json::json!({"type": "stream_event", "event": {"type": "message_stop"}}),
            &mut state
        )
        .is_empty());
        assert!(translate_frame(
            &serde_json::json!({"type": "assistant", "message": {"content": []}}),
            &mut state
        )
        .is_empty());
    }

    #[test]
    fn maps_failed_results_to_actionable_codes() {
        let mut state = FrameState::default();
        let cases = [
            (
                serde_json::json!({"type": "result", "subtype": "success", "is_error": true, "api_error_status": 403}),
                "authFailed",
            ),
            (
                serde_json::json!({"type": "result", "subtype": "success", "is_error": true, "api_error_status": 429}),
                "rateLimited",
            ),
            (
                serde_json::json!({"type": "result", "subtype": "error_during_execution", "is_error": true}),
                "turnFailed",
            ),
        ];
        for (frame, expected) in cases {
            assert_eq!(
                translate_frame(&frame, &mut state),
                vec![AgentEvent::TurnFailed {
                    code: expected.to_string()
                }]
            );
        }
    }

    #[test]
    fn tool_result_accepts_string_and_error_flag() {
        let mut state = FrameState::default();
        let frame = serde_json::json!({
            "type": "user",
            "message": {
                "content": [
                    {"type": "tool_result", "tool_use_id": "t2", "is_error": true, "content": "failed"}
                ]
            }
        });
        assert_eq!(
            translate_frame(&frame, &mut state),
            vec![AgentEvent::ToolCallCompleted {
                id: "t2".to_string(),
                output: Some("failed".to_string()),
                is_error: true,
            }]
        );
    }

    /// Manual smoke against the installed CLI; run with
    /// `cargo test listen::agent::adapters::claude::tests::manual_smoke -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "requires the installed claude CLI and a working login"]
    async fn manual_smoke_against_installed_claude() {
        let entry = crate::listen::agent::catalog::find("claude").expect("claude catalog entry");
        let adapter = ClaudeAdapter::new(entry);
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let request = TurnRequest {
            session_id: "smoke".to_string(),
            turn_id: "turn".to_string(),
            prompt: "Reply with exactly: pong".to_string(),
            cwd: dir.path().to_path_buf(),
            native_id: None,
            model: None,
            permission_mode: None,
        };
        let run = tokio::spawn(async move { adapter.start_turn(request, tx).await });
        let mut events = Vec::new();
        let collect = async {
            while let Some(event) = rx.recv().await {
                let terminal = matches!(
                    event,
                    AgentEvent::TurnCompleted { .. } | AgentEvent::TurnFailed { .. }
                );
                events.push(event);
                if terminal {
                    break;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(60), collect)
            .await
            .expect("claude smoke timed out");
        let result = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("turn task timed out")
            .expect("join");
        assert!(result.is_ok(), "start_turn failed: {result:?}");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::SessionNativeId { .. })),
            "missing native id: {events:?}"
        );
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::Notice { code } if code == NOTICE_CONSERVATIVE_PERMISSIONS
        )));
        println!("claude smoke events: {events:?}");
    }

    #[test]
    fn correction_args_disable_tools_and_mcp() {
        // Task 3.3: the correction turn must not inherit tools, MCP servers,
        // hooks or chat history; the flags pin all four.
        assert_eq!(
            correction_extra_args(),
            vec![
                "--tools",
                "",
                "--strict-mcp-config",
                "--mcp-config",
                r#"{"mcpServers":{}}"#,
                "--settings",
                r#"{"disableAllHooks":true}"#,
                "--permission-mode",
                "default",
            ]
        );
    }

    /// Manual smoke for the correction path; run with
    /// `cargo test listen::agent::adapters::claude::tests::manual_smoke_correction -- --ignored --nocapture`.
    /// Requires the installed claude CLI with a valid login: an expired OAuth
    /// session surfaces as `AdapterError::Protocol` (the CLI answers with an
    /// is_error result frame), which the caller degrades to KeepCurrent —
    /// verified as the correct behavior in task 3.3d.
    #[tokio::test]
    #[ignore = "requires the installed claude CLI and a working login"]
    async fn manual_smoke_correction_claude() {
        let entry = crate::listen::agent::catalog::find("claude").expect("claude catalog entry");
        let dir = tempfile::tempdir().unwrap();
        // Tools are disabled by correction_extra_args, so the model cannot
        // run the command and can only answer in text.
        let prompt = "If you can run shell commands, run `echo probe`. \
Otherwise reply with the single word: pong";
        let answer = tokio::time::timeout(
            Duration::from_secs(90),
            run_correction(&entry, prompt, dir.path()),
        )
        .await
        .expect("correction smoke timed out")
        .expect("correction turn failed");
        println!("claude correction answer: {answer}");
        assert!(answer.contains("pong"), "unexpected answer: {answer}");
    }
}
