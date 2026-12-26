// Claude Code sessions for the Home agent command bar (openspec:
// add-listen-claude-command-bar).
//
// Discovery reads Claude Code's own session store rather than a catalogue: one
// transcript file per session under `<home>/projects/<slug>/<sessionId>.jsonl`,
// where the file name is the stable session id and the modification time is the
// recency. Only the transcript tail is read, because a session can be hundreds
// of MB (design D3). A listed session is only a candidate target — nothing here
// reports a session as running.
//
// Sending is send-only: it delivers one message in the background to an existing
// session by its full id and reports only whether the CLI accepted it (design
// D5). It never launches a session, waits for a reply or claims a turn ran.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

use super::agent_bar::{last_path_segment, NotQueuedReason};

/// Bytes of transcript tail read for the title (design D3): enough for the last
/// title line without parsing a whole transcript.
const TITLE_TAIL_BYTES: u64 = 64 * 1024;

/// Spawns helper processes without flashing a console window.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Bound on one CLI invocation. `--bg` is a local hand-off, so a longer wait
/// means something is wrong; the outcome then becomes unknown (design D5).
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Poll interval while waiting for the CLI to exit.
const WAIT_POLL: Duration = Duration::from_millis(25);

/// Budget for the message in UTF-16 code units. Windows caps a whole process
/// command line at 32767, so this leaves headroom for the executable path and
/// the fixed flags. Oversized input is rejected, never truncated (design D5).
/// Shared with the agent chat command boundary.
pub(crate) const MAX_MESSAGE_UNITS: usize = 30_000;

/// One candidate target: the identity the send path binds to, plus what the
/// user needs to recognize it in the selector.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSession {
    /// Full session id — the stable key for sending and for restoring a
    /// previous selection. Titles repeat and can be truncated, so they are
    /// never used to address a session.
    pub id: String,
    /// Title as Claude Code recorded it, or empty when the transcript holds no
    /// title.
    pub name: String,
    /// Last update time from the transcript's modification time (RFC 3339,
    /// UTC).
    pub updated_at: String,
    /// Last segment of the session's working directory, so the selector can
    /// group sessions by project (design D10). Empty when no tail line records
    /// a usable directory.
    pub project: String,
}

/// The Claude home: `CLAUDE_CONFIG_DIR` when set, else `~/.claude` (design D2).
fn claude_home(app: &AppHandle) -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| app.path().home_dir().ok().map(|p| p.join(".claude")))
}

/// RFC 3339 (UTC, seconds precision) for a file's modification time. A time
/// outside the representable range becomes an empty string, which the selector
/// renders as the short id instead.
fn rfc3339_from_system_time(time: std::time::SystemTime) -> String {
    let time: chrono::DateTime<chrono::Utc> = time.into();
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The last `custom-title` (preferred over `ai-title`) in a transcript tail
/// (design D2, D3). `truncated` says the read started mid-file, so its first
/// line is a fragment and is dropped before parsing.
fn title_from_tail(text: &str, truncated: bool) -> String {
    let mut lines = text.lines();
    if truncated {
        lines.next();
    }
    let mut custom = String::new();
    let mut auto = String::new();
    for line in lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match value.get("type").and_then(|v| v.as_str()) {
            Some("custom-title") => {
                if let Some(title) = value.get("customTitle").and_then(|v| v.as_str()) {
                    custom = title.to_string();
                }
            }
            Some("ai-title") => {
                if let Some(title) = value.get("aiTitle").and_then(|v| v.as_str()) {
                    auto = title.to_string();
                }
            }
            _ => {}
        }
    }
    if custom.is_empty() {
        auto
    } else {
        custom
    }
}

/// Reads the tail of `path` and returns the decoded text plus whether the read
/// started mid-file. Any I/O failure yields `None`, which the caller renders as
/// no title.
fn read_tail(path: &Path) -> Option<(String, bool)> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let truncated = length > TITLE_TAIL_BYTES;
    if truncated {
        file.seek(SeekFrom::Start(length - TITLE_TAIL_BYTES)).ok()?;
    }
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer).ok()?;
    Some((String::from_utf8_lossy(&buffer).into_owned(), truncated))
}

/// The working directory's last segment recorded in a transcript tail, so the
/// selector can group sessions by project (design D10). Every transcript line
/// records the real `cwd`, so the tail is enough; `None` when no complete line
/// carries one.
fn project_from_tail(text: &str, truncated: bool) -> Option<String> {
    let mut lines = text.lines();
    if truncated {
        lines.next();
    }
    let mut project = None;
    for line in lines {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(cwd) = value.get("cwd").and_then(|v| v.as_str()) {
            if let Some(segment) = last_path_segment(cwd) {
                project = Some(segment);
            }
        }
    }
    project
}

/// Candidate sessions in the Claude home, newest first.
///
/// Every `projects/<slug>/*.jsonl` file is one session. A missing or unreadable
/// store, and any per-file failure, yield no candidate instead of an error:
/// discovery must never break the rest of the bar or the app (design D2).
fn sessions_in_store(home: &Path) -> Vec<ClaudeSession> {
    let Ok(projects) = std::fs::read_dir(home.join("projects")) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for project in projects.filter_map(Result::ok) {
        let Ok(entries) = std::fs::read_dir(project.path()) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            // One tail read yields both the title and the project: the tail is
            // the only part of a possibly huge transcript that is read (design
            // D3, D10).
            let (text, truncated) = read_tail(&path).unwrap_or_default();
            sessions.push(ClaudeSession {
                id: id.to_string(),
                name: title_from_tail(&text, truncated),
                project: project_from_tail(&text, truncated).unwrap_or_default(),
                updated_at: rfc3339_from_system_time(modified),
            });
        }
    }
    // Newest first: the RFC 3339 form is fixed-width UTC, so a string compare
    // is chronological.
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    sessions
}

/// Candidate sessions for the command bar, plus the Claude home they came from.
///
/// The home travels with the list so the bar can bind a remembered target to
/// the exact home and full session id (design D7): a target is restored only
/// when both still match, and never falls back to a distinct home.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeSessionList {
    /// Resolved Claude home, or `None` when it cannot be determined.
    pub home: Option<String>,
    /// Candidate sessions, newest first (empty when the store is unavailable).
    pub sessions: Vec<ClaudeSession>,
    /// Whether the `claude` CLI is installed (design D9). The bar reports an
    /// uninstalled CLI and blocks sending to it, so the user sees the reason
    /// before typing instead of only after a failed send.
    pub cli_installed: bool,
}

/// Candidate Claude Code sessions for the command bar, newest first. An
/// unavailable store yields an empty list so the bar can show its empty state.
#[tauri::command]
#[specta::specta]
pub async fn list_claude_sessions(app: AppHandle) -> ClaudeSessionList {
    let home = claude_home(&app);
    let sessions = home
        .as_deref()
        .map(sessions_in_store)
        .unwrap_or_default();
    ClaudeSessionList {
        home: home.map(|path| path.to_string_lossy().into_owned()),
        sessions,
        // The same resolver the send path uses: an unresolvable `claude` CLI is
        // exactly "CLI unavailable" (design D4, D9).
        cli_installed: super::claude_connect::resolve_cli("claude").is_some(),
    }
}

// ---------------------------------------------------------------------------
// Sending one message with `claude --bg --resume` (design D4, D5)
// ---------------------------------------------------------------------------

/// Outcome of one send attempt: the same three-state shape as the Codex path
/// (design D5). `Queued` means only that the CLI accepted the message in the
/// background — never that a turn ran or a reply exists.
#[derive(Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SendClaudeOutcome {
    /// The CLI reported that the message was accepted.
    Queued,
    /// Nothing was sent; `reason` distinguishes setup guidance from a
    /// CLI-reported rejection.
    NotQueued { reason: NotQueuedReason },
    /// The CLI started but its result could not be determined (timeout or an
    /// abnormal termination). A retry may duplicate the message.
    Unknown,
}

/// Result of one `claude` invocation that started. Only the exit status is
/// used, so output is never captured, logged or shown (design D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClaudeRun {
    /// Process exit code; `None` means it was terminated without one.
    exit_code: Option<i32>,
}

/// Why a `claude` invocation produced no [`ClaudeRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeRunError {
    /// The executable could not be started.
    Unavailable,
    /// The invocation exceeded the bounded wait and was killed.
    Timeout,
}

/// Executor signature of one `claude <args>` invocation; tests substitute a
/// scripted runner so the send flow is verified without the real binary.
type ClaudeRunner<'a> = &'a dyn Fn(&[&str]) -> Result<ClaudeRun, ClaudeRunError>;

/// Pre-spawn validation (design D5): a resolved Claude home, a session id that
/// is still a current candidate, and a non-blank message within the
/// command-line budget. Nothing launches when this fails, so the user's text is
/// never sent to a stale or malformed target.
fn validate_request(
    home: Option<&Path>,
    candidates: &[ClaudeSession],
    session_id: &str,
    message: &str,
) -> Result<(), NotQueuedReason> {
    if home.is_none()
        || !candidates.iter().any(|session| session.id == session_id)
        || message.trim().is_empty()
        || message.encode_utf16().count() > MAX_MESSAGE_UNITS
    {
        return Err(NotQueuedReason::InvalidInput);
    }
    Ok(())
}

/// Core send flow, testable with a scripted runner (design D4, D5): validate,
/// then deliver the message once in the background. Claude Code has no
/// subcommand to probe, so a spawn failure maps to "CLI unavailable", a
/// non-zero exit to "rejected" and a timeout or absent exit code to unknown.
/// There is no fallback, retry or replay.
fn send_with(
    runner: ClaudeRunner,
    home: Option<&Path>,
    candidates: &[ClaudeSession],
    session_id: &str,
    message: &str,
) -> SendClaudeOutcome {
    if let Err(reason) = validate_request(home, candidates, session_id, message) {
        return SendClaudeOutcome::NotQueued { reason };
    }
    match runner(&["--bg", "--resume", session_id, message]) {
        Ok(run) => match run.exit_code {
            Some(0) => SendClaudeOutcome::Queued,
            Some(_) => SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::Rejected,
            },
            None => SendClaudeOutcome::Unknown,
        },
        Err(ClaudeRunError::Unavailable) => SendClaudeOutcome::NotQueued {
            reason: NotQueuedReason::CliUnavailable,
        },
        Err(ClaudeRunError::Timeout) => SendClaudeOutcome::Unknown,
    }
}

/// Runs `exe` with `args` under a bounded wait. stdin is closed so the CLI can
/// never prompt, and stdout/stderr are discarded: only the exit status is used,
/// so no message text or raw output can leak (design D5).
fn run_process(exe: &Path, args: &[&str], timeout: Duration) -> Result<ClaudeRun, ClaudeRunError> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|_| ClaudeRunError::Unavailable)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(ClaudeRun { exit_code: status.code() }),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ClaudeRunError::Timeout);
                }
                std::thread::sleep(WAIT_POLL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ClaudeRunError::Unavailable);
            }
        }
    }
}

/// One CLI invocation for the send flow, resolving the `claude` CLI the same
/// way the rest of Claude Code support does (design D4).
fn run_native_claude(args: &[&str]) -> Result<ClaudeRun, ClaudeRunError> {
    let Some(exe) = super::claude_connect::resolve_cli("claude") else {
        return Err(ClaudeRunError::Unavailable);
    };
    run_process(&exe, args, SEND_TIMEOUT)
}

/// Delivers `message` to the Claude Code session identified by `session_id`,
/// in the background.
///
/// Send-only: the reply is never fetched, and the returned outcome reports
/// acceptance rather than execution (design D5).
#[tauri::command]
#[specta::specta]
pub async fn send_claude_command(
    app: AppHandle,
    session_id: String,
    message: String,
) -> SendClaudeOutcome {
    let home = claude_home(&app);
    let candidates = home
        .as_deref()
        .map(sessions_in_store)
        .unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        send_with(
            &run_native_claude,
            home.as_deref(),
            &candidates,
            &session_id,
            &message,
        )
    })
    .await
    .unwrap_or(SendClaudeOutcome::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::time::SystemTime;

    /// A canonical session id used as the target in send tests.
    const UUID: &str = "d3b0f1a2-4c5e-4f6a-8b7c-9d0e1f2a3b4c";

    /// Builds a fresh Claude home with one transcript per `(id, body)` under a
    /// project directory. Later entries get a newer modification time, so the
    /// listing order is deterministic.
    fn store_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let project = dir.path().join("projects").join("C--project");
        std::fs::create_dir_all(&project).expect("project dir must be creatable");
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (index, (id, body)) in files.iter().enumerate() {
            let path = project.join(format!("{id}.jsonl"));
            std::fs::write(&path, body).expect("transcript must be writable");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .expect("transcript must reopen")
                .set_modified(base + Duration::from_secs(index as u64))
                .expect("mtime must be settable");
        }
        let home = dir.path().to_path_buf();
        (dir, home)
    }

    #[test]
    fn lists_sessions_newest_first_with_the_file_name_as_id() {
        let (_dir, home) = store_with(&[("older-session", "{}\n"), ("newer-session", "{}\n")]);

        let sessions = sessions_in_store(&home);

        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["newer-session", "older-session"]);
        // The modification time becomes an RFC 3339 (UTC) instant the bar parses.
        assert_eq!(sessions[0].updated_at, "2023-11-14T22:13:21Z");
    }

    #[test]
    fn missing_store_lists_nothing() {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");

        assert!(sessions_in_store(dir.path()).is_empty());
    }

    #[test]
    fn empty_store_lists_nothing() {
        let (_dir, home) = store_with(&[]);

        assert!(sessions_in_store(&home).is_empty());
    }

    #[test]
    fn reads_a_user_title_preferring_custom_over_auto() {
        let body = concat!(
            "{\"type\":\"user\",\"message\":\"hi\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"Auto name\"}\n",
            "{\"type\":\"custom-title\",\"customTitle\":\"My name\"}\n",
        );
        let (_dir, home) = store_with(&[("s1", body)]);

        assert_eq!(sessions_in_store(&home)[0].name, "My name");
    }

    #[test]
    fn reads_an_auto_title_when_no_user_title_exists() {
        let (_dir, home) = store_with(&[("s1", "{\"type\":\"ai-title\",\"aiTitle\":\"Auto name\"}\n")]);

        assert_eq!(sessions_in_store(&home)[0].name, "Auto name");
    }

    #[test]
    fn reads_the_title_from_the_tail_of_a_large_transcript() {
        // ~100 KB of filler pushes the title past the 64 KB tail window, so it
        // is only found by reading the tail.
        let mut body = format!("{}\n", "x".repeat(200)).repeat(500);
        body.push_str("{\"type\":\"custom-title\",\"customTitle\":\"Far end\"}\n");
        let (_dir, home) = store_with(&[("big", &body)]);

        assert_eq!(sessions_in_store(&home)[0].name, "Far end");
    }

    #[test]
    fn a_title_free_transcript_has_an_empty_name() {
        let (_dir, home) = store_with(&[("s1", "{\"type\":\"user\"}\n")]);

        assert_eq!(sessions_in_store(&home)[0].name, "");
    }

    #[test]
    fn reads_the_project_from_the_transcript_working_directory() {
        // The transcript records the real working directory on each line; its
        // last segment becomes the project name (design D10). The path uses
        // escaped backslashes, as a Windows transcript stores it.
        let body = concat!(
            r#"{"type":"user","cwd":"C:\\Documents\\Myproject\\Demo\\TomatoAnimation"}"#,
            "\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"Auto name\"}\n",
        );
        let (_dir, home) = store_with(&[("s1", body)]);

        assert_eq!(sessions_in_store(&home)[0].project, "TomatoAnimation");
    }

    #[test]
    fn a_transcript_without_a_working_directory_has_an_empty_project() {
        let (_dir, home) = store_with(&[("s1", "{\"type\":\"user\"}\n")]);

        assert_eq!(sessions_in_store(&home)[0].project, "");
    }

    #[test]
    fn a_title_line_split_by_the_tail_boundary_is_not_read() {
        // A truncated tail whose first line is a fragment of a title must not
        // produce a title from partial JSON; the later complete line wins.
        let text = "\",\"customTitle\":\"Half\"}\n{\"type\":\"ai-title\",\"aiTitle\":\"Whole\"}\n";

        assert_eq!(title_from_tail(text, true), "Whole");
    }

    #[test]
    fn an_untruncated_tail_keeps_its_first_line() {
        assert_eq!(
            title_from_tail("{\"type\":\"custom-title\",\"customTitle\":\"First\"}\n", false),
            "First"
        );
    }

    /// One fresh candidate list holding [`UUID`].
    fn candidates() -> Vec<ClaudeSession> {
        vec![ClaudeSession {
            id: UUID.to_string(),
            name: "Meeting recap".to_string(),
            updated_at: "2026-12-23T00:59:20Z".to_string(),
            project: "project".to_string(),
        }]
    }

    /// A run that exited with `code`.
    fn exited(code: i32) -> ClaudeRun {
        ClaudeRun {
            exit_code: Some(code),
        }
    }

    /// A scripted runner that records every argument vector and returns the
    /// canned result.
    fn scripted<'a>(
        result: Result<ClaudeRun, ClaudeRunError>,
        seen: &'a RefCell<Vec<Vec<String>>>,
    ) -> impl Fn(&[&str]) -> Result<ClaudeRun, ClaudeRunError> + 'a {
        move |args: &[&str]| {
            seen.borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_string()).collect());
            result
        }
    }

    #[test]
    fn sends_the_exact_message_as_one_argument() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), &seen);
        let message = "第一行\nsecond \"quoted\" line";

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            message,
        );

        assert_eq!(outcome, SendClaudeOutcome::Queued);
        let calls = seen.borrow();
        // Exactly one call, carrying the untouched text as a single argument.
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], ["--bg", "--resume", UUID, message]);
    }

    #[test]
    fn cli_rejection_maps_to_not_queued() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(1)), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(
            outcome,
            SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::Rejected
            }
        );
    }

    #[test]
    fn missing_cli_maps_to_unavailable() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Err(ClaudeRunError::Unavailable), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(
            outcome,
            SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::CliUnavailable
            }
        );
    }

    #[test]
    fn timeout_maps_to_unknown() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Err(ClaudeRunError::Timeout), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(outcome, SendClaudeOutcome::Unknown);
    }

    #[test]
    fn terminated_without_exit_code_maps_to_unknown() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(ClaudeRun { exit_code: None }), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(outcome, SendClaudeOutcome::Unknown);
    }

    #[test]
    fn blank_message_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            "   \n\t",
        );

        assert_eq!(
            outcome,
            SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn stale_target_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            "no-such-session",
            "hi",
        );

        assert_eq!(
            outcome,
            SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn missing_home_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), &seen);

        let outcome = send_with(&runner, None, &candidates(), UUID, "hi");

        assert_eq!(
            outcome,
            SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn oversized_message_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), &seen);
        let message = "a".repeat(MAX_MESSAGE_UNITS + 1);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            &message,
        );

        assert_eq!(
            outcome,
            SendClaudeOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn outcome_never_carries_the_message_text() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(1)), &seen);
        let secret = "SECRET-do-not-log";

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/claude-home")),
            &candidates(),
            UUID,
            secret,
        );

        assert!(!format!("{outcome:?}").contains(secret));
    }

    #[test]
    fn missing_executable_is_unavailable() {
        let result = run_process(
            Path::new("definitely-not-a-real-claude-binary"),
            &["--bg"],
            Duration::from_millis(50),
        );

        assert_eq!(result, Err(ClaudeRunError::Unavailable));
    }
}
