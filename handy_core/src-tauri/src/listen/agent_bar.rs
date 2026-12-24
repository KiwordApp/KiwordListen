// Codex sessions for the Home agent command bar (openspec:
// add-listen-agent-command-bar).
//
// Discovery reads Codex's own catalogue of local threads rather than the
// rollout transcripts: the catalogue already holds the id, display title and
// recency, is the store the Codex desktop app reads for its Recents list, and
// holds only locally resumable conversations. A listed thread is only a
// candidate target — nothing here reports a session as running.
//
// Sending is send-only: it queues one message into an existing thread by its
// full UUID and reports only whether the CLI accepted it (design D8). It never
// launches a session, waits for a reply or claims a turn ran.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags};
use tauri::{AppHandle, Manager};

/// Codex's local thread catalogue, relative to the Codex home. The desktop app
/// reads this store for its Recents list, so its order matches what the user
/// sees there.
const CATALOG_DB: &str = "sqlite/codex.db";

/// One candidate target: the identity the send path binds to, plus what the
/// user needs to recognize it in the selector.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CodexSession {
    /// Full thread UUID — the stable key for sending and for restoring a
    /// previous selection. Titles repeat and can be truncated, so they are
    /// never used to address a session.
    pub id: String,
    /// Title as Codex recorded it.
    pub name: String,
    /// Last update time recorded by Codex (RFC 3339, UTC).
    pub updated_at: String,
    /// Last segment of the thread's working directory, so the selector can
    /// group sessions by project (design D10). Empty when the directory has no
    /// usable last segment.
    pub project: String,
}

/// The last segment of a filesystem path, for either separator, so a working
/// directory becomes the project name shown in the selector (design D10). A
/// path with no usable segment (empty or separator-only) yields `None`.
pub(super) fn last_path_segment(path: &str) -> Option<String> {
    path.rsplit(|c| c == '/' || c == '\\')
        .find(|segment| !segment.is_empty())
        .map(str::to_string)
}

/// The Codex home: `CODEX_HOME` when set, else `~/.codex` (the same
/// resolution the Skills library uses to find the Codex config).
fn codex_home(app: &AppHandle) -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| app.path().home_dir().ok().map(|p| p.join(".codex")))
}

/// Candidate sessions in the catalogue `db`, newest first.
///
/// The query mirrors the desktop app's Recents list — non-missing threads by
/// recency — and keeps only locally resumable conversations: a remote ChatGPT
/// thread is stored without a local working directory and cannot be resumed, so
/// it is never a send target. A missing, unreadable or locked database, and any
/// query failure, yield no candidates instead of an error: discovery must never
/// break the rest of the bar or the app (design D2).
fn sessions_in_catalog(db: &Path) -> Vec<CodexSession> {
    let Ok(conn) = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return Vec::new();
    };
    // A short wait rides out a writer's lock instead of failing the read; the
    // bar still shows its empty state if the wait runs out.
    let _ = conn.busy_timeout(Duration::from_millis(500));
    let Ok(mut statement) = conn.prepare(
        "SELECT thread_id, display_title, source_recency_at, cwd \
         FROM local_thread_catalog \
         WHERE missing_candidate = 0 AND cwd IS NOT NULL \
         ORDER BY source_recency_at DESC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, f64>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok)
        .map(|(id, name, recency, cwd)| CodexSession {
            id,
            name,
            updated_at: rfc3339_from_epoch_seconds(recency),
            project: last_path_segment(&cwd).unwrap_or_default(),
        })
        .collect()
}

/// RFC 3339 (UTC, seconds precision) for an epoch time as Codex stores it. A
/// value outside the representable range becomes an empty string, which the
/// selector renders as the short id instead.
fn rfc3339_from_epoch_seconds(seconds: f64) -> String {
    if !seconds.is_finite() {
        return String::new();
    }
    let whole = seconds.floor();
    let nanos = ((seconds - whole) * 1_000_000_000.0).round().clamp(0.0, 999_999_999.0);
    Utc.timestamp_opt(whole as i64, nanos as u32)
        .single()
        .map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// Candidate sessions for the command bar, plus the Codex home they came from.
///
/// The home travels with the list so the bar can bind a remembered target to
/// the exact home and full thread id (design D6): a target is restored only
/// when both still match, and never falls back to a distinct home.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CodexSessionList {
    /// Resolved Codex home, or `None` when it cannot be determined.
    pub home: Option<String>,
    /// Candidate sessions, newest first (empty when the catalogue is
    /// unavailable).
    pub sessions: Vec<CodexSession>,
    /// Whether a supported native Codex CLI is installed (design D9). The bar
    /// reports an uninstalled CLI and blocks sending to it, so the user sees
    /// the reason before typing instead of only after a failed send.
    pub cli_installed: bool,
}

/// Candidate Codex sessions for the command bar, newest first. An unavailable
/// catalogue yields an empty list so the bar can show its empty state.
#[tauri::command]
#[specta::specta]
pub async fn list_codex_sessions(app: AppHandle) -> CodexSessionList {
    let home = codex_home(&app);
    let sessions = home
        .as_deref()
        .map(|home| sessions_in_catalog(&home.join(CATALOG_DB)))
        .unwrap_or_default();
    CodexSessionList {
        home: home.map(|path| path.to_string_lossy().into_owned()),
        sessions,
        // The same signal the send path uses: no resolved native executable is
        // exactly "CLI unavailable" (design D3, D9).
        cli_installed: resolve_native_codex().is_some(),
    }
}

// ---------------------------------------------------------------------------
// Sending one message with `codex queue` (design D3, D6, D8)
// ---------------------------------------------------------------------------

/// Spawns helper processes without flashing a console window.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Bound on one CLI invocation. `queue` is a local store write, so a longer
/// wait means something is wrong; the outcome then becomes unknown (D8).
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Poll interval while waiting for the CLI to exit.
const WAIT_POLL: Duration = Duration::from_millis(25);

/// Budget for the message in UTF-16 code units. Windows caps a whole process
/// command line at 32767, so this leaves headroom for the executable path and
/// the fixed flags. Oversized input is rejected, never truncated (D8).
const MAX_MESSAGE_UNITS: usize = 30_000;

/// Outcome of one send attempt. `Queued` means only that the CLI accepted the
/// message into the session's queue — never that a turn ran or a reply exists.
#[derive(Debug, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SendCodexOutcome {
    /// The CLI reported that the message was accepted.
    Queued,
    /// Nothing was sent; `reason` distinguishes setup guidance from a
    /// CLI-reported rejection.
    NotQueued { reason: NotQueuedReason },
    /// The CLI started but its result could not be determined (timeout or an
    /// abnormal termination). A retry may duplicate the message.
    Unknown,
}

/// Why a send did not queue anything (design D8). Categories are localized;
/// raw process output is never surfaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum NotQueuedReason {
    /// No supported native Codex CLI could be started.
    CliUnavailable,
    /// The installed CLI has no `queue` subcommand and needs an upgrade.
    UnsupportedCli,
    /// The request was rejected before launch: an unresolvable Codex home, a
    /// target that is not a current candidate, or a blank or oversized
    /// message.
    InvalidInput,
    /// The CLI ran and reported that the message was not queued.
    Rejected,
}

/// Result of one `codex` invocation that started. Only the exit status is
/// used, so output is never captured, logged or shown (D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CodexRun {
    /// Process exit code; `None` means it was terminated without one.
    exit_code: Option<i32>,
}

/// Why a `codex` invocation produced no [`CodexRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexRunError {
    /// The executable could not be started.
    Unavailable,
    /// The invocation exceeded the bounded wait and was killed.
    Timeout,
}

/// Executor signature of one `codex <args>` invocation; tests substitute a
/// scripted runner so the send flow is verified without the real binary.
type CodexRunner<'a> = &'a dyn Fn(&[&str]) -> Result<CodexRun, CodexRunError>;

/// Pre-spawn validation (design D6, D8): a resolved Codex home, a full thread
/// UUID that is still a current candidate, and a non-blank message within the
/// command-line budget. Nothing launches when this fails, so the user's text
/// is never sent to a stale or malformed target.
fn validate_request(
    home: Option<&Path>,
    candidates: &[CodexSession],
    thread_id: &str,
    message: &str,
) -> Result<(), NotQueuedReason> {
    if home.is_none()
        || uuid::Uuid::parse_str(thread_id).is_err()
        || !candidates.iter().any(|session| session.id == thread_id)
        || message.trim().is_empty()
        || message.encode_utf16().count() > MAX_MESSAGE_UNITS
    {
        return Err(NotQueuedReason::InvalidInput);
    }
    Ok(())
}

/// Maps one completed `codex queue` invocation to the user-visible outcome
/// (design D8): acceptance to queued, a reported failure to not queued, and a
/// missing exit code (killed) to unknown.
fn outcome_from_run(run: CodexRun) -> SendCodexOutcome {
    match run.exit_code {
        Some(0) => SendCodexOutcome::Queued,
        Some(_) => SendCodexOutcome::NotQueued {
            reason: NotQueuedReason::Rejected,
        },
        None => SendCodexOutcome::Unknown,
    }
}

/// Core send flow, testable with a scripted runner (design D3, D8): validate,
/// confirm `queue` support with a side-effect-free `--help` probe, then queue
/// the message exactly once. There is no fallback, retry or replay.
fn send_with(
    runner: CodexRunner,
    home: Option<&Path>,
    candidates: &[CodexSession],
    thread_id: &str,
    message: &str,
) -> SendCodexOutcome {
    if let Err(reason) = validate_request(home, candidates, thread_id, message) {
        return SendCodexOutcome::NotQueued { reason };
    }
    // The probe also tells a missing executable (unavailable) apart from an
    // installed CLI without `queue` (unsupported); the two need different
    // setup guidance.
    match runner(&["queue", "--help"]) {
        Err(CodexRunError::Unavailable) => {
            return SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::CliUnavailable,
            }
        }
        Err(CodexRunError::Timeout) => return SendCodexOutcome::Unknown,
        Ok(run) if run.exit_code == Some(0) => {}
        Ok(_) => {
            return SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::UnsupportedCli,
            }
        }
    }
    match runner(&["queue", "--thread", thread_id, "--message", message]) {
        Ok(run) => outcome_from_run(run),
        Err(CodexRunError::Unavailable) => SendCodexOutcome::NotQueued {
            reason: NotQueuedReason::CliUnavailable,
        },
        Err(CodexRunError::Timeout) => SendCodexOutcome::Unknown,
    }
}

/// Native `codex` executable, verified to exist (design D3).
///
/// The npm package puts JS/cmd shims on `PATH` that spawn a per-platform
/// executable buried inside the package. D3 forbids launching those shims, so
/// a shim's directory is used only to locate the npm prefix and then the
/// vendored executable inside it. A directly installed `codex.exe` wins.
#[cfg(target_os = "windows")]
fn resolve_native_codex() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let direct = dir.join("codex.exe");
        if direct.is_file() {
            Some(direct)
        } else {
            native_codex_in_prefix(&dir)
        }
    })
}

/// Beta targets Windows desktop (proposal), so another platform reports the
/// CLI as unavailable instead of guessing at a shim.
#[cfg(not(target_os = "windows"))]
fn resolve_native_codex() -> Option<PathBuf> {
    None
}

/// Looks for the vendored native executable under the npm prefix that owns
/// `codex.cmd`. Returns `None` when `prefix` is not such a prefix.
#[cfg(target_os = "windows")]
fn native_codex_in_prefix(prefix: &Path) -> Option<PathBuf> {
    if !prefix.join("codex.cmd").is_file() {
        return None;
    }
    // <prefix>/node_modules/@openai/codex/node_modules/@openai/codex-<platform>
    let packages = prefix.join("node_modules/@openai/codex/node_modules/@openai");
    std::fs::read_dir(packages)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("codex-"))
        .find_map(|entry| native_exe_in_vendor(&entry.path().join("vendor")))
}

/// `<vendor>/<target-triple>/bin/codex.exe` for whichever platform package
/// holds the vendor directory.
#[cfg(target_os = "windows")]
fn native_exe_in_vendor(vendor: &Path) -> Option<PathBuf> {
    std::fs::read_dir(vendor)
        .ok()?
        .filter_map(Result::ok)
        .map(|triple| triple.path().join("bin").join("codex.exe"))
        .find(|exe| exe.is_file())
}

/// Runs `exe` with `args` under a bounded wait. stdin is closed so the CLI can
/// never prompt, and stdout/stderr are discarded: only the exit status is
/// used, so no message text or raw output can leak (design D8).
fn run_process(exe: &Path, args: &[&str], timeout: Duration) -> Result<CodexRun, CodexRunError> {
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
    let mut child = cmd.spawn().map_err(|_| CodexRunError::Unavailable)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(CodexRun { exit_code: status.code() }),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CodexRunError::Timeout);
                }
                std::thread::sleep(WAIT_POLL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CodexRunError::Unavailable);
            }
        }
    }
}

/// One CLI invocation for the send flow, using the production timeout.
fn run_native_codex(exe: &Path, args: &[&str]) -> Result<CodexRun, CodexRunError> {
    run_process(exe, args, SEND_TIMEOUT)
}

/// Queues `message` into the Codex session identified by `thread_id`.
///
/// Send-only: the reply is never fetched, and the returned outcome reports
/// queue acceptance rather than execution (design D8).
#[tauri::command]
#[specta::specta]
pub async fn send_codex_command(
    app: AppHandle,
    thread_id: String,
    message: String,
) -> SendCodexOutcome {
    let home = codex_home(&app);
    let candidates = home
        .as_deref()
        .map(|home| sessions_in_catalog(&home.join(CATALOG_DB)))
        .unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || {
        let exe = resolve_native_codex();
        let runner = |args: &[&str]| match exe.as_deref() {
            Some(exe) => run_native_codex(exe, args),
            None => Err(CodexRunError::Unavailable),
        };
        send_with(&runner, home.as_deref(), &candidates, &thread_id, &message)
    })
    .await
    .unwrap_or(SendCodexOutcome::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// One catalogue row as discovery reads it: `(thread_id, display_title,
    /// source_kind, source_recency_at, missing_candidate)`.
    type Row<'a> = (&'a str, &'a str, &'a str, f64, i64);

    /// Builds a fresh tempdir holding a catalogue DB with `rows`, and returns
    /// the dir (kept alive by the caller) and the DB path.
    fn catalog_with(rows: &[Row]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let path = dir.path().join(CATALOG_DB);
        std::fs::create_dir_all(dir.path().join("sqlite")).expect("sqlite dir must be creatable");
        let conn = Connection::open(&path).expect("catalog must be creatable");
        conn.execute_batch(
            "CREATE TABLE local_thread_catalog (
                thread_id TEXT NOT NULL,
                display_title TEXT NOT NULL,
                source_kind TEXT NOT NULL,
                source_recency_at REAL NOT NULL,
                missing_candidate INTEGER NOT NULL DEFAULT 0,
                cwd TEXT
            );",
        )
        .expect("schema must be creatable");
        for (id, title, kind, recency, missing) in rows {
            // A remote thread has no working directory; everything else does.
            let cwd: Option<&str> = if *kind == "chatgpt" { None } else { Some("C:/project") };
            conn.execute(
                "INSERT INTO local_thread_catalog \
                 (thread_id, display_title, source_kind, source_recency_at, missing_candidate, cwd) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, title, kind, recency, missing, cwd],
            )
            .expect("row must be insertable");
        }
        (dir, path)
    }

    #[test]
    fn lists_local_sessions_newest_first() {
        let (_dir, path) = catalog_with(&[
            ("older", "Older", "vscode", 1_700_000_000.0, 0),
            ("newer", "Newer", "vscode", 1_798_000_000.0, 0),
        ]);

        let sessions = sessions_in_catalog(&path);

        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["newer", "older"]);
        assert_eq!(sessions[0].name, "Newer");
        // Epoch seconds become an RFC 3339 (UTC) instant the bar can parse.
        assert_eq!(sessions[0].updated_at, "2026-12-23T04:26:40Z");
        // The working directory's last segment becomes the project name.
        assert_eq!(sessions[0].project, "project");
    }

    #[test]
    fn takes_the_last_path_segment_for_either_separator() {
        // A project name is the last segment of the session's directory,
        // whichever separator the store recorded (design D10).
        assert_eq!(
            last_path_segment("C:/Documents/Demo/TomatoAnimation"),
            Some("TomatoAnimation".to_string())
        );
        assert_eq!(
            last_path_segment("C:\\Documents\\Demo\\TomatoAnimation"),
            Some("TomatoAnimation".to_string())
        );
        // A trailing separator is ignored; a path with no segment has none.
        assert_eq!(
            last_path_segment("C:/Documents/Demo/"),
            Some("Demo".to_string())
        );
        assert_eq!(last_path_segment(""), None);
        assert_eq!(last_path_segment("/"), None);
    }

    #[test]
    fn missing_catalog_lists_nothing() {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let missing = dir.path().join(CATALOG_DB);

        assert!(sessions_in_catalog(&missing).is_empty());
    }

    #[test]
    fn empty_catalog_lists_nothing() {
        let (_dir, path) = catalog_with(&[]);

        assert!(sessions_in_catalog(&path).is_empty());
    }

    #[test]
    fn skips_remote_and_missing_threads() {
        let (_dir, path) = catalog_with(&[
            ("local", "Local", "vscode", 1_798_000_000.0, 0),
            ("remote", "Remote", "chatgpt", 1_799_000_000.0, 0),
            ("gone", "Gone", "vscode", 1_799_500_000.0, 1),
        ]);

        let sessions = sessions_in_catalog(&path);

        // The remote thread cannot be resumed and the missing one is not in the
        // catalogue any more, so neither is offered as a target.
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["local"]);
    }

    /// A canonical thread UUID used as the target in send tests.
    const UUID: &str = "d3b0f1a2-4c5e-4f6a-8b7c-9d0e1f2a3b4c";

    /// One fresh Codex home, its candidate list holding [`UUID`].
    fn candidates() -> Vec<CodexSession> {
        vec![CodexSession {
            id: UUID.to_string(),
            name: "Meeting recap".to_string(),
            updated_at: "2026-12-23T00:59:20.9812244Z".to_string(),
            project: "project".to_string(),
        }]
    }

    /// A run that exited with `code`.
    fn exited(code: i32) -> CodexRun {
        CodexRun {
            exit_code: Some(code),
        }
    }

    /// A scripted runner that records every argument vector and answers the
    /// `queue --help` probe and the queue call from separate canned results.
    fn scripted<'a>(
        help: Result<CodexRun, CodexRunError>,
        queue: Result<CodexRun, CodexRunError>,
        seen: &'a RefCell<Vec<Vec<String>>>,
    ) -> impl Fn(&[&str]) -> Result<CodexRun, CodexRunError> + 'a {
        move |args: &[&str]| {
            seen.borrow_mut()
                .push(args.iter().map(|arg| (*arg).to_string()).collect());
            if args.len() == 2 && args[1] == "--help" {
                help
            } else {
                queue
            }
        }
    }

    #[test]
    fn queues_the_exact_message_as_one_argument() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), Ok(exited(0)), &seen);
        let message = "第一行\nsecond \"quoted\" line";

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            message,
        );

        assert_eq!(outcome, SendCodexOutcome::Queued);
        let calls = seen.borrow();
        // The side-effect-free probe, then exactly one queue call carrying the
        // untouched text as a single argument value.
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1], ["queue", "--thread", UUID, "--message", message]);
    }

    #[test]
    fn cli_rejection_maps_to_not_queued() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), Ok(exited(1)), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(
            outcome,
            SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::Rejected
            }
        );
    }

    #[test]
    fn missing_cli_maps_to_unavailable() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(
            Err(CodexRunError::Unavailable),
            Err(CodexRunError::Unavailable),
            &seen,
        );

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(
            outcome,
            SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::CliUnavailable
            }
        );
        // The probe fails first, so the message never reaches a queue call.
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn cli_without_queue_maps_to_unsupported() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(2)), Ok(exited(0)), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(
            outcome,
            SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::UnsupportedCli
            }
        );
        assert_eq!(seen.borrow().len(), 1);
    }

    #[test]
    fn timeout_maps_to_unknown() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), Err(CodexRunError::Timeout), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(outcome, SendCodexOutcome::Unknown);
    }

    #[test]
    fn terminated_without_exit_code_maps_to_unknown() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(
            Ok(exited(0)),
            Ok(CodexRun { exit_code: None }),
            &seen,
        );

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            "hi",
        );

        assert_eq!(outcome, SendCodexOutcome::Unknown);
    }

    #[test]
    fn blank_message_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), Ok(exited(0)), &seen);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            "   \n\t",
        );

        assert_eq!(
            outcome,
            SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn stale_target_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), Ok(exited(0)), &seen);
        let other = "00000000-0000-0000-0000-000000000001";

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            other,
            "hi",
        );

        assert_eq!(
            outcome,
            SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn oversized_message_is_rejected_before_launch() {
        let seen = RefCell::new(Vec::new());
        let runner = scripted(Ok(exited(0)), Ok(exited(0)), &seen);
        let message = "a".repeat(MAX_MESSAGE_UNITS + 1);

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            &message,
        );

        assert_eq!(
            outcome,
            SendCodexOutcome::NotQueued {
                reason: NotQueuedReason::InvalidInput
            }
        );
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn outcome_never_carries_the_message_text() {
        let seen = RefCell::new(Vec::new());
        // A CLI failure whose (discarded) output would echo the input must not
        // leak the text into the outcome.
        let runner = scripted(Ok(exited(0)), Ok(exited(1)), &seen);
        let secret = "SECRET-do-not-log";

        let outcome = send_with(
            &runner,
            Some(Path::new("C:/codex-home")),
            &candidates(),
            UUID,
            secret,
        );

        assert!(!format!("{outcome:?}").contains(secret));
    }

    #[test]
    fn missing_executable_is_unavailable() {
        let result = run_process(
            Path::new("definitely-not-a-real-codex-binary"),
            &["queue"],
            Duration::from_millis(50),
        );

        assert_eq!(result, Err(CodexRunError::Unavailable));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn resolves_native_exe_from_the_npm_prefix() {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let bin = dir.path().join(
            "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin",
        );
        std::fs::create_dir_all(&bin).expect("vendor tree must be creatable");
        std::fs::write(bin.join("codex.exe"), b"stub").expect("exe must be writable");
        std::fs::write(dir.path().join("codex.cmd"), b"@echo off").expect("shim must be writable");

        assert_eq!(native_codex_in_prefix(dir.path()), Some(bin.join("codex.exe")));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn prefix_without_shim_resolves_nothing() {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");

        assert_eq!(native_codex_in_prefix(dir.path()), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn captures_the_exit_code_of_a_finished_process() {
        let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());

        let result = run_process(
            Path::new(&cmd),
            &["/c", "exit", "3"],
            Duration::from_secs(30),
        );

        assert_eq!(
            result,
            Ok(CodexRun {
                exit_code: Some(3)
            })
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn slow_but_successful_process_still_reports_its_code() {
        // A process that takes about a second must still be awaited and its
        // code reported, not mistaken for a timeout.
        let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());

        let result = run_process(
            Path::new(&cmd),
            &["/c", "ping", "-n", "2", "127.0.0.1"],
            Duration::from_secs(30),
        );

        assert_eq!(
            result,
            Ok(CodexRun {
                exit_code: Some(0)
            })
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn bounded_wait_kills_a_long_running_process() {
        // `ping -n 6` blocks for about five seconds; a short timeout must kill
        // it and report a timeout instead of hanging.
        let cmd = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());

        let result = run_process(
            Path::new(&cmd),
            &["/c", "ping", "-n", "6", "127.0.0.1"],
            Duration::from_millis(300),
        );

        assert_eq!(result, Err(CodexRunError::Timeout));
    }
}
