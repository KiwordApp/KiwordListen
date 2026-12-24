// One-click MCP connection for Claude Desktop and Claude Code (FR-16).
//
// Claude Desktop: the command's ONLY job is to merge a `kiword-listen` entry
// into claude_desktop_config.json; kiword never launches the MCP server
// process itself (design §6.3) — Claude Desktop pulls it up on demand over
// stdio. The write is idempotent: an already-identical entry is left
// untouched and no duplicate entry can ever be appended (FR-16 AC).
//
// Claude Code: registration goes through the official `claude` CLI instead
// (design D1) — the CLI owns ~/.claude.json and kiword never writes a format
// it does not control.

use std::path::{Path, PathBuf};

use serde_json::Value;
use tauri::{AppHandle, Manager};

/// Key under `mcpServers` in claude_desktop_config.json; also the MCP server
/// name used with the `claude` CLI.
const SERVER_KEY: &str = "kiword-listen";
/// Name of the standalone MCP server binary shipped next to kiword.exe.
const SERVER_EXE: &str = "kiword-listen-mcp-server.exe";

/// Spawns helper processes without flashing a console window.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Connection metadata for the UI (FR-16): where the entry was merged and
/// which paths were wired, so feedback can show them and localize guidance.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeConnectResult {
    /// Absolute path of claude_desktop_config.json that now holds the entry.
    pub config_path: String,
    /// Absolute path of the MCP server executable wired into the config.
    pub server_exe_path: String,
    /// Absolute listen.db path passed to the MCP server via --db.
    pub db_path: String,
}

/// Failure kinds the UI maps to localized recovery guidance (FR-16). No
/// variant is returned after the config file has been modified.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum ClaudeConnectError {
    /// The sibling MCP server binary is missing (incomplete install); the
    /// config was left untouched.
    MissingServerExecutable { exe_path: String },
    /// Claude's config file is not a JSON object (or `mcpServers` is
    /// malformed); nothing was modified.
    InvalidConfig { config_path: String, message: String },
    /// The config file could not be written.
    ConfigWriteFailed { config_path: String, message: String },
    /// Environment failures with no better category.
    Unexpected { message: String },
}

/// Absolute path of the MCP server binary, verified to exist. It is installed
/// next to the main executable, so a sibling lookup is the single source of
/// truth; a missing binary means an incomplete install (FR-16).
fn verified_server_exe_path() -> Result<PathBuf, ClaudeConnectError> {
    let exe = std::env::current_exe()
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?;
    let path = exe.with_file_name(SERVER_EXE);
    if !path.exists() {
        return Err(ClaudeConnectError::MissingServerExecutable {
            exe_path: path.display().to_string(),
        });
    }
    Ok(path)
}

/// Microsoft Store (MSIX) package directory of Claude Desktop, e.g.
/// `...\Packages\Claude_<publisher>`. MSIX installs virtualize %APPDATA%
/// writes into the package's LocalCache, so the packaged app reads its
/// config from there instead of the roaming path. Returns the package dir
/// when such a package exists.
pub(super) fn store_claude_package_dir(app: &AppHandle) -> Option<PathBuf> {
    let packages = app.path().local_data_dir().ok()?.join("Packages");
    std::fs::read_dir(packages)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("Claude_"))
        })
}

/// Current Claude Desktop data directory (`%LOCALAPPDATA%\Claude-Data\<id>\`),
/// which holds the whole profile — the Chromium caches AND
/// claude_desktop_config.json — for recent Windows builds. The `<id>` folder
/// is the package family name in lower case; there is exactly one, so the
/// first subdirectory wins. Returns None on builds that keep the config
/// elsewhere.
fn claude_data_dir(app: &AppHandle) -> Option<PathBuf> {
    let root = app.path().local_data_dir().ok()?.join("Claude-Data");
    std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.is_dir())
}

/// Resolves claude_desktop_config.json (shared by connect and disconnect).
/// Claude Desktop's config location moved across builds:
///   * recent builds keep everything under `%LOCALAPPDATA%\Claude-Data\<id>\`;
///   * earlier MSIX builds virtualized %APPDATA% into the package LocalCache;
///   * older installs read the plain roaming `%APPDATA%\Claude\` path.
/// The newest scheme that is actually present wins, so writes always land in
/// the file the running Claude Desktop reads.
fn claude_desktop_config_path(app: &AppHandle) -> Result<PathBuf, ClaudeConnectError> {
    let claude_dir = if let Some(dir) = claude_data_dir(app) {
        dir
    } else if let Some(package) = store_claude_package_dir(app) {
        package.join("LocalCache").join("Roaming").join("Claude")
    } else {
        app.path()
            .data_dir()
            .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
            .join("Claude")
    };
    Ok(claude_dir.join("claude_desktop_config.json"))
}

/// Parses and validates Claude Desktop config text (fail loud on corruption,
/// FR-16): an unparseable file must never be silently overwritten with the
/// user's other MCP entries lost. An empty file is a normal first-connect
/// state and parses as an empty object.
fn parse_claude_config(display: &str, text: &str) -> Result<Value, ClaudeConnectError> {
    let config = if text.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(text).map_err(|e| ClaudeConnectError::InvalidConfig {
            config_path: display.to_string(),
            message: e.to_string(),
        })?
    };
    if !config.is_object() {
        return Err(ClaudeConnectError::InvalidConfig {
            config_path: display.to_string(),
            message: "root is not a JSON object".into(),
        });
    }
    Ok(config)
}

/// Serializes and persists a validated config object with the same on-disk
/// format the connect flow always wrote (pretty-printed, trailing newline).
fn write_claude_config(config_path: &Path, config: &Value) -> Result<(), ClaudeConnectError> {
    let display = config_path.display().to_string();
    let mut text = serde_json::to_string_pretty(config)
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?;
    text.push('\n');
    std::fs::write(config_path, text).map_err(|e| ClaudeConnectError::ConfigWriteFailed {
        config_path: display,
        message: e.to_string(),
    })
}

/// Shared connect flow for the JSON-config desktop clients (Claude Desktop
/// and WorkBuddy): both keep a `mcpServers` object in a per-client JSON file,
/// so one implementation serves them. Idempotent, and preserves every
/// unrelated entry the user may have.
fn connect_desktop_like(
    app: &AppHandle,
    config_path: &Path,
    replace: Option<bool>,
) -> Result<ClaudeConnectResult, ClaudeConnectError> {
    // Verify the sibling MCP server binary BEFORE touching the config: an
    // incomplete install must fail without any side effect (FR-16).
    let exe_path = verified_server_exe_path()?;

    // The database location mirrors StorageManager::new: portable installs
    // keep data next to the exe, regular installs use the per-user app data
    // dir. The absolute path is passed via --db so the MCP server also works
    // for portable installs (it cannot re-derive portable layout itself).
    let db_path = crate::portable::app_data_dir(app)
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
        .join("listen.db");

    let config_display = config_path.display().to_string();
    let exe_display = exe_path.display().to_string();
    let db_display = db_path.display().to_string();

    // A missing file is normal (first connect) and starts from an empty
    // object; an unparseable existing file must fail loudly.
    let mut config = match std::fs::read_to_string(config_path) {
        Ok(text) => parse_claude_config(&config_display, &text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(ClaudeConnectError::InvalidConfig {
            config_path: config_display, message: e.to_string(),
        }),
    };

    let entry = serde_json::json!({
        "command": exe_path,
        "args": ["--db", db_path],
    });

    // Idempotency (FR-16 AC): an identical entry means nothing to write, but
    // the caller still gets the metadata its success feedback needs.
    if config.get("mcpServers").and_then(|s| s.get(SERVER_KEY)) != Some(&entry) {
        let servers = config
            .as_object_mut()
            .expect("checked is_object above")
            .entry("mcpServers")
            .or_insert_with(|| serde_json::json!({}));
        let Some(servers_obj) = servers.as_object_mut() else {
            return Err(ClaudeConnectError::InvalidConfig {
                config_path: config_display.clone(),
                message: "mcpServers is not an object".into(),
            });
        };
        // Keyed insert overwrites our own previous entry; every unrelated
        // entry the user may have is preserved as-is.
        if servers_obj.contains_key(SERVER_KEY) && replace != Some(true) {
            return Err(ClaudeConnectError::Unexpected { message: "Registration changed; check again before replacing it.".into() });
        }
        servers_obj.insert(SERVER_KEY.to_string(), entry);

        std::fs::create_dir_all(config_path.parent().expect("config path has a parent"))
            .map_err(|e| ClaudeConnectError::ConfigWriteFailed {
                config_path: config_display.clone(),
                message: e.to_string(),
            })?;
        write_claude_config(config_path, &config)?;
    }

    Ok(ClaudeConnectResult {
        config_path: config_display,
        server_exe_path: exe_display,
        db_path: db_display,
    })
}

#[tauri::command]
#[specta::specta]
pub fn connect_listen_claude_desktop(
    app: AppHandle,
    replace: Option<bool>,
) -> Result<ClaudeConnectResult, ClaudeConnectError> {
    let config_path = claude_desktop_config_path(&app)?;
    connect_desktop_like(&app, &config_path, replace)
}

/// WorkBuddy keeps its MCP servers in `~/.workbuddy/mcp.json` under the same
/// `mcpServers` JSON object shape as Claude Desktop.
fn workbuddy_config_path(app: &AppHandle) -> Result<PathBuf, ClaudeConnectError> {
    Ok(app
        .path()
        .home_dir()
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
        .join(".workbuddy")
        .join("mcp.json"))
}

/// One-click connect for WorkBuddy: merges the kiword-listen entry into
/// `~/.workbuddy/mcp.json` for the desktop app to launch over stdio.
#[tauri::command]
#[specta::specta]
pub fn connect_listen_workbuddy(
    app: AppHandle,
    replace: Option<bool>,
) -> Result<ClaudeConnectResult, ClaudeConnectError> {
    let config_path = workbuddy_config_path(&app)?;
    connect_desktop_like(&app, &config_path, replace)
}

/// Success metadata of the Claude Desktop disconnect command.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDisconnectResult {
    /// Absolute path of claude_desktop_config.json the entry was removed from.
    pub config_path: String,
}

/// Disconnect flow, testable against an arbitrary config file path: removes
/// only our `mcpServers.kiword-listen` key; every unrelated entry the user
/// may have survives untouched. A missing entry — or a missing config file
/// altogether — is a no-op success so the action is always safe to press
/// (design D4). Corrupted files still fail loudly: pretending a disconnect
/// succeeded would leave the user with a stale entry.
fn disconnect_claude_desktop_at(
    config_path: &Path,
) -> Result<ClaudeDisconnectResult, ClaudeConnectError> {
    let display = config_path.display().to_string();
    // No config file at all: our entry was never registered.
    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ClaudeDisconnectResult { config_path: display });
        }
        Err(e) => return Err(ClaudeConnectError::Unexpected { message: e.to_string() }),
    };
    let mut config = parse_claude_config(&display, &text)?;

    let removed = match config.get_mut("mcpServers") {
        Some(Value::Object(servers)) => servers.remove(SERVER_KEY).is_some(),
        // Malformed mcpServers cannot hold our key, but corruption must fail
        // loudly instead of masquerading as a successful disconnect.
        Some(_) => {
            return Err(ClaudeConnectError::InvalidConfig {
                config_path: display,
                message: "mcpServers is not an object".into(),
            });
        }
        None => false,
    };
    if removed {
        write_claude_config(config_path, &config)?;
    }
    Ok(ClaudeDisconnectResult { config_path: display })
}

/// One-click disconnect for Claude Desktop: removes the kiword-listen entry
/// from claude_desktop_config.json, leaving every other MCP server intact.
#[tauri::command]
#[specta::specta]
pub fn disconnect_listen_claude_desktop(
    app: AppHandle,
) -> Result<ClaudeDisconnectResult, ClaudeConnectError> {
    let config_path = claude_desktop_config_path(&app)?;
    disconnect_claude_desktop_at(&config_path)
}

/// One-click disconnect for WorkBuddy: removes the kiword-listen entry from
/// `~/.workbuddy/mcp.json`, leaving every other MCP server intact.
#[tauri::command]
#[specta::specta]
pub fn disconnect_listen_workbuddy(
    app: AppHandle,
) -> Result<ClaudeDisconnectResult, ClaudeConnectError> {
    let config_path = workbuddy_config_path(&app)?;
    disconnect_claude_desktop_at(&config_path)
}

/// Outcome of the restart so the UI can report exactly what happened.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeRestartResult {
    /// Whether a running Claude Desktop was found and terminated.
    pub killed: bool,
    /// Whether Claude Desktop was (re)launched afterwards.
    pub launched: bool,
}

/// Failure kinds of the restart flow. Nothing is relaunched on `KillFailed`.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum ClaudeRestartError {
    /// Running Claude processes could not be terminated (e.g. elevated).
    KillFailed { message: String },
    /// Claude was closed but relaunching it failed; the user must open it
    /// manually.
    LaunchFailed { message: String },
    /// Automatic restart is only implemented for Windows.
    Unsupported,
}

/// Force-closes Claude Desktop and starts it again so it reloads the freshly
/// written MCP config. Closing the window only hides Claude (the tray keeps
/// claude.exe alive), so a plain kill is required. The UI must ask for the
/// user's confirmation first: the kill interrupts running conversations.
#[tauri::command]
#[specta::specta]
pub fn restart_listen_claude_desktop(
    app: AppHandle,
) -> Result<ClaudeRestartResult, ClaudeRestartError> {
    restart_claude_desktop(&app)
}

/// Image name of every Claude Desktop process (MSIX and regular installs).
#[cfg(target_os = "windows")]
const CLAUDE_PROCESS: &str = "claude.exe";

#[cfg(target_os = "windows")]
fn restart_claude_desktop(
    app: &AppHandle,
) -> Result<ClaudeRestartResult, ClaudeRestartError> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    // Force-kill every Claude Desktop process without flashing a console
    // window. Exit code 128 means no matching process was running, which is
    // not an error.
    let kill = Command::new("taskkill")
        .args(["/F", "/IM", CLAUDE_PROCESS])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| ClaudeRestartError::KillFailed {
            message: e.to_string(),
        })?;
    let killed = kill.status.success();
    if !killed && kill.status.code() != Some(128) {
        return Err(ClaudeRestartError::KillFailed {
            message: String::from_utf8_lossy(&kill.stderr).trim().to_string(),
        });
    }

    // Give Windows a moment to release the MSIX activation state before
    // relaunching, otherwise the start may attach to the dying instance.
    if killed {
        std::thread::sleep(std::time::Duration::from_millis(1000));
    }

    // Microsoft Store (MSIX) build: activate through the shell with the
    // AppUserModelId `<package family>!Claude`; spawning the exe under
    // WindowsApps directly is blocked by permissions.
    if let Some(package) = store_claude_package_dir(app) {
        let family = package
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        Command::new("explorer.exe")
            .arg(format!("shell:AppsFolder\\{family}!Claude"))
            .spawn()
            .map_err(|e| ClaudeRestartError::LaunchFailed {
                message: e.to_string(),
            })?;
        return Ok(ClaudeRestartResult {
            killed,
            launched: true,
        });
    }

    // Regular install: the per-user install location is a known constant;
    // without it there is nothing to relaunch and the user starts manually.
    let exe = app
        .path()
        .local_data_dir()
        .map_err(|e| ClaudeRestartError::LaunchFailed {
            message: e.to_string(),
        })?
        .join("AnthropicClaude")
        .join("claude.exe");
    if !exe.exists() {
        return Ok(ClaudeRestartResult {
            killed,
            launched: false,
        });
    }
    Command::new(&exe)
        .spawn()
        .map_err(|e| ClaudeRestartError::LaunchFailed {
            message: e.to_string(),
        })?;
    Ok(ClaudeRestartResult {
        killed,
        launched: true,
    })
}

#[cfg(not(target_os = "windows"))]
fn restart_claude_desktop(
    _app: &AppHandle,
) -> Result<ClaudeRestartResult, ClaudeRestartError> {
    Err(ClaudeRestartError::Unsupported)
}

// ---------------------------------------------------------------------------
// Claude Code (CLI) registration
//
// Every operation shells out to the official `claude` CLI with an argv
// vector (design D1): `mcp add` / `mcp get` / `mcp remove` at user scope.
// Paths are validated before spawn, preserving the fail-loud-before-write
// discipline of the Desktop flow. The CLI refuses to overwrite an existing
// entry, so a diverged one is replaced via remove-then-add.
// ---------------------------------------------------------------------------

/// Exit status and captured output of one `claude` CLI invocation, kept as a
/// plain struct (instead of std::process::Output) so tests can drive the
/// flows with canned responses.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CliRun {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

impl CliRun {
    /// Combined output text, because the CLI prints errors on either stream.
    fn text(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

/// Executor signature of one `claude <args>` invocation; tests substitute a
/// scripted runner so the connect/disconnect logic is verified without the
/// real binary.
type CliRunner<'a> = &'a dyn Fn(&[&str]) -> std::io::Result<CliRun>;

/// Success metadata of the Claude Code connect command.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeConnectResult {
    /// CLI scope the entry is registered in (always "user").
    pub scope: String,
    /// Absolute path of the MCP server executable passed to `mcp add`.
    pub server_exe_path: String,
    /// Absolute listen.db path passed to the MCP server via --db.
    pub db_path: String,
}

/// Failure kinds of the Claude Code flows. kiword never writes Claude Code's
/// config itself, so no variant leaves a half-written file behind.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum ClaudeCodeError {
    /// The sibling MCP server binary is missing (incomplete install).
    MissingServerExecutable { exe_path: String },
    /// The `claude` CLI is not on PATH. `manual_command` carries the exact
    /// registration command for copy-paste guidance (design D2).
    CliUnavailable { manual_command: String },
    /// The CLI ran but failed in an unexpected way.
    CliFailed { operation: String, message: String },
    /// Environment failures with no better category.
    Unexpected { message: String },
}

/// Renders the exact `claude mcp add` command a user can run manually when
/// the CLI is not detected (design D2).
fn manual_add_command(exe: &str, db: &str) -> String {
    format!("claude mcp add --scope user {SERVER_KEY} -- \"{exe}\" --db \"{db}\"")
}

/// Renders the manual removal counterpart of [manual_add_command].
fn manual_remove_command() -> String {
    format!("claude mcp remove {SERVER_KEY} -s user")
}

/// Locates the Claude Code CLI on PATH, probing the native executable before
/// the npm shim (the same names the `Clients` detection uses). Shared with the
/// Home command bar's send path (design D4).
pub(super) fn resolve_cli(name: &str) -> Option<PathBuf> {
    let names = if cfg!(windows) {
        vec![format!("{name}.exe"), format!("{name}.cmd")]
    } else {
        vec![name.to_owned()]
    };
    std::env::split_paths(std::env::var_os("PATH").as_ref()?).find_map(|dir| {
        names
            .iter()
            .map(|n| dir.join(n))
            .find(|p| p.is_file())
    })
}

/// The real CLI executor: resolves `claude` on PATH and captures its output
/// without flashing a console window.
fn real_cli_runner(args: &[&str]) -> std::io::Result<CliRun> {
    run_client_cli("claude", args)
}

fn run_client_cli(name: &str, args: &[&str]) -> std::io::Result<CliRun> {
    let Some(cli) = resolve_cli(name) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{name} CLI not found on PATH"),
        ));
    };
    let mut cmd = std::process::Command::new(&cli);
    cmd.args(args);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output()?;
    Ok(CliRun {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Runs one CLI invocation, mapping a missing `claude` binary to the manual-
/// guidance error and other spawn failures to `Unexpected`.
fn cli_run(
    runner: CliRunner,
    args: &[&str],
    manual_command: &str,
) -> Result<CliRun, ClaudeCodeError> {
    runner(args).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ClaudeCodeError::CliUnavailable {
                manual_command: manual_command.to_string(),
            }
        } else {
            ClaudeCodeError::Unexpected {
                message: e.to_string(),
            }
        }
    })
}

/// One entry as `claude mcp get` renders it. Both lines are printed raw, so
/// an argument containing spaces is NOT quoted
/// (`Args: --db C:\my data\listen.db`).
#[derive(Debug, PartialEq, Eq)]
struct RenderedEntry {
    command: String,
    args: String,
}

/// Parses the `Command:` / `Args:` lines out of `claude mcp get` output.
/// Returns None when either line is absent (defensive parse, design D3):
/// callers must then treat the entry as not verifiably ours.
fn parse_rendered_entry(output: &str) -> Option<RenderedEntry> {
    let mut command = None;
    let mut args = None;
    for line in output.lines() {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix("Command: ") {
            command = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("Args: ") {
            args = Some(rest.to_string());
        }
    }
    Some(RenderedEntry {
        command: command?,
        args: args?,
    })
}

/// How the CLI renders our expected entry's Args line: the stored array
/// joined with single spaces.
fn expected_args_rendering(db: &str) -> String {
    format!("--db {db}")
}

/// Registration state of our key as seen by the CLI.
#[derive(Debug, PartialEq, Eq)]
enum ExistingEntry {
    Missing,
    Identical,
    Diverged,
}

/// Probes `claude mcp get kiword-listen` and classifies the entry. An
/// unparseable existing entry counts as diverged: it cannot be verified as
/// ours, and replacing our own key is always safe.
fn probe_existing_entry(
    runner: CliRunner,
    exe: &str,
    db: &str,
    manual_command: &str,
) -> Result<ExistingEntry, ClaudeCodeError> {
    let run = cli_run(runner, &["mcp", "get", SERVER_KEY], manual_command)?;
    if run.exit_code == 0 {
        return Ok(match parse_rendered_entry(&run.stdout) {
            Some(entry)
                if entry.command == exe && entry.args == expected_args_rendering(db) =>
            {
                ExistingEntry::Identical
            }
            _ => ExistingEntry::Diverged,
        });
    }
    if run.text().contains("No MCP server named") {
        Ok(ExistingEntry::Missing)
    } else {
        Err(ClaudeCodeError::CliFailed {
            operation: "mcp get".into(),
            message: run.text().trim().to_string(),
        })
    }
}

/// Adds our entry at user scope through the official CLI (design D1).
fn add_claude_code_entry(
    runner: CliRunner,
    exe: &str,
    db: &str,
    manual_command: &str,
) -> Result<(), ClaudeCodeError> {
    let args = [
        "mcp",
        "add",
        "--scope",
        "user",
        SERVER_KEY,
        "--",
        exe,
        "--db",
        db,
    ];
    let run = cli_run(runner, &args, manual_command)?;
    if run.exit_code == 0 {
        Ok(())
    } else {
        Err(ClaudeCodeError::CliFailed {
            operation: "mcp add".into(),
            message: run.text().trim().to_string(),
        })
    }
}

/// Removes our user-scope entry; the CLI's "not registered" outcome maps to
/// idempotent success (design D4).
fn remove_claude_code_entry(
    runner: CliRunner,
    manual_command: &str,
) -> Result<(), ClaudeCodeError> {
    let run = cli_run(
        runner,
        &["mcp", "remove", SERVER_KEY, "-s", "user"],
        manual_command,
    )?;
    if run.exit_code == 0 || run.text().contains("No MCP server named") {
        Ok(())
    } else {
        Err(ClaudeCodeError::CliFailed {
            operation: "mcp remove".into(),
            message: run.text().trim().to_string(),
        })
    }
}

/// Shared connect flow: probe first so an identical entry is left untouched
/// (idempotent, FR-16 semantics), and a diverged one is replaced through
/// remove-then-add because `mcp add` refuses to overwrite.
fn connect_claude_code_with(
    runner: CliRunner,
    exe: &str,
    db: &str,
    replace: bool,
) -> Result<ClaudeCodeConnectResult, ClaudeCodeError> {
    let manual_command = manual_add_command(exe, db);
    match probe_existing_entry(runner, exe, db, &manual_command)? {
        ExistingEntry::Identical => {}
        ExistingEntry::Missing => add_claude_code_entry(runner, exe, db, &manual_command)?,
        ExistingEntry::Diverged => {
            if !replace {
                return Err(ClaudeCodeError::Unexpected { message: "Registration changed; check again before replacing it.".into() });
            }
            remove_claude_code_entry(runner, &manual_command)?;
            add_claude_code_entry(runner, exe, db, &manual_command)?;
        }
    }
    Ok(ClaudeCodeConnectResult {
        scope: "user".into(),
        server_exe_path: exe.to_string(),
        db_path: db.to_string(),
    })
}

/// One-click connect for Claude Code: registers the kiword-listen MCP server
/// at user scope via `claude mcp add` so the standalone server binary is
/// launched by Claude Code on demand over stdio.
#[tauri::command]
#[specta::specta]
pub fn connect_listen_claude_code(
    app: AppHandle,
    replace: Option<bool>,
) -> Result<ClaudeCodeConnectResult, ClaudeCodeError> {
    // Validate the sibling MCP server binary BEFORE spawning the CLI.
    let exe_path = verified_server_exe_path().map_err(|e| match e {
        ClaudeConnectError::MissingServerExecutable { exe_path } => {
            ClaudeCodeError::MissingServerExecutable { exe_path }
        }
        ClaudeConnectError::Unexpected { message } => ClaudeCodeError::Unexpected { message },
        _ => ClaudeCodeError::Unexpected {
            message: "unexpected executable validation failure".into(),
        },
    })?;
    // Same database location as the Desktop flow (StorageManager layout).
    let db_path = crate::portable::app_data_dir(&app)
        .map_err(|e| ClaudeCodeError::Unexpected {
            message: e.to_string(),
        })?
        .join("listen.db");
    connect_claude_code_with(
        &real_cli_runner,
        &exe_path.display().to_string(),
        &db_path.display().to_string(),
        replace == Some(true),
    )
}

/// Success metadata of the Claude Code disconnect command.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeDisconnectResult {
    /// CLI scope the entry was removed from (always "user").
    pub scope: String,
}

/// Shared disconnect flow: a single `mcp remove` at user scope. Removing does
/// not touch kiword's own files, so no path validation precedes it; the CLI's
/// "not registered" outcome maps to idempotent success (design D4).
fn disconnect_claude_code_with(
    runner: CliRunner,
) -> Result<ClaudeCodeDisconnectResult, ClaudeCodeError> {
    remove_claude_code_entry(runner, &manual_remove_command())?;
    Ok(ClaudeCodeDisconnectResult {
        scope: "user".into(),
    })
}

/// One-click disconnect for Claude Code: unregisters the kiword-listen MCP
/// server at user scope via `claude mcp remove`. Not being registered is a
/// no-op success, so the action is always safe to press (design D4).
#[tauri::command]
#[specta::specta]
pub fn disconnect_listen_claude_code() -> Result<ClaudeCodeDisconnectResult, ClaudeCodeError> {
    disconnect_claude_code_with(&real_cli_runner)
}

// ---------------------------------------------------------------------------
// Per-client status snapshot (design D3, FR-16)
//
// Read-only probes that tell the settings UI whether the kiword-listen entry
// is registered in each supported client, so it can render connect vs
// disconnect. Unlike the write flows, a probe must never fail the snapshot:
// every undeterminable situation maps to `unavailable`.
// ---------------------------------------------------------------------------

/// Connection status of the kiword-listen entry in one MCP client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum McpClientStatus {
    /// The client has no kiword-listen entry (or no config file at all).
    NotInstalled,
    /// The entry is registered exactly as kiword would write it.
    Installed,
    /// An entry with our key exists but points somewhere else.
    Diverged,
    /// The probe could not run (client not installed, CLI missing, config
    /// corrupt), so the state cannot be determined.
    Unavailable,
}

/// Per-client status snapshot consumed by the settings UI (design D3).
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusSnapshot {
    pub codex: McpClientStatus,
    pub claude_desktop: McpClientStatus,
    pub claude_code: McpClientStatus,
    pub workbuddy: McpClientStatus,
}

/// Expected MCP server exe and listen.db paths WITHOUT requiring the binary
/// to exist: status probing only compares path strings, so an incomplete
/// install must not block reporting whether an entry is registered.
fn expected_server_paths(app: &AppHandle) -> Result<(PathBuf, PathBuf), ClaudeConnectError> {
    let exe = std::env::current_exe()
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
        .with_file_name(SERVER_EXE);
    let db = crate::portable::app_data_dir(app)
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
        .join("listen.db");
    Ok((exe, db))
}

/// Read-only Claude Desktop probe against an arbitrary config path
/// (testable). A missing config file means our entry was never registered;
/// an unreadable or corrupt file means the state cannot be determined —
/// status is a passive observation and must not fail the whole snapshot.
fn claude_desktop_status_at(config_path: &Path, exe: &str, db: &str) -> McpClientStatus {
    let text = match std::fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return McpClientStatus::NotInstalled;
        }
        Err(_) => return McpClientStatus::Unavailable,
    };
    let Ok(config) = parse_claude_config(&config_path.display().to_string(), &text) else {
        return McpClientStatus::Unavailable;
    };
    let entry = serde_json::json!({
        "command": exe,
        "args": ["--db", db],
    });
    match config.get("mcpServers") {
        Some(Value::Object(servers)) => match servers.get(SERVER_KEY) {
            Some(v) if *v == entry => McpClientStatus::Installed,
            Some(_) => McpClientStatus::Diverged,
            None => McpClientStatus::NotInstalled,
        },
        // A malformed mcpServers section cannot hold our key, but it also
        // means the config is corrupt: report undeterminable, not absent.
        Some(_) => McpClientStatus::Unavailable,
        None => McpClientStatus::NotInstalled,
    }
}

/// Read-only Claude Code probe: classifies the `mcp get` outcome. Reuses the
/// connect flow's entry probe so status and connect always agree on what
/// "identical" means (the CLI's unparseable output counts as diverged —
/// defensively never a false "installed", design D3).
fn claude_code_status_with(runner: CliRunner, exe: &str, db: &str) -> McpClientStatus {
    let manual_command = manual_add_command(exe, db);
    match probe_existing_entry(runner, exe, db, &manual_command) {
        Ok(ExistingEntry::Missing) => McpClientStatus::NotInstalled,
        Ok(ExistingEntry::Identical) => McpClientStatus::Installed,
        Ok(ExistingEntry::Diverged) => McpClientStatus::Diverged,
        // Missing CLI or unexpected CLI failure: state cannot be determined.
        Err(_) => McpClientStatus::Unavailable,
    }
}

fn codex_entry_status(entry: &Value, exe: &str, db: &str) -> McpClientStatus {
    let transport = &entry["transport"];
    if entry["enabled"] == true
        && transport["type"] == "stdio"
        && transport["command"] == exe
        && transport["args"] == serde_json::json!(["--db", db])
    {
        McpClientStatus::Installed
    } else {
        McpClientStatus::Diverged
    }
}

fn codex_probe(exe: &str, db: &str) -> Result<McpClientStatus, String> {
    let run = run_client_cli("codex", &["mcp", "get", SERVER_KEY, "--json"])
        .map_err(|e| e.to_string())?;
    if run.exit_code != 0 {
        if run.text().contains("No MCP server named 'kiword-listen' found") {
            return Ok(McpClientStatus::NotInstalled);
        }
        return Err(run.text());
    }
    let entry = serde_json::from_str(&run.stdout).map_err(|e| e.to_string())?;
    Ok(codex_entry_status(&entry, exe, db))
}

#[tauri::command]
#[specta::specta]
pub async fn connect_listen_codex(app: AppHandle, replace: bool) -> Result<(), ClaudeCodeError> {
    let unexpected = |message| ClaudeCodeError::Unexpected { message };
    let (exe, db) = expected_server_paths(&app).map_err(|e| unexpected(format!("{e:?}")))?;
    if !exe.is_file() {
        return Err(ClaudeCodeError::MissingServerExecutable { exe_path: exe.display().to_string() });
    }
    let (exe, db) = (exe.display().to_string(), db.display().to_string());
    if resolve_cli("codex").is_none() {
        return Err(ClaudeCodeError::CliUnavailable {
            manual_command: format!("codex mcp add {SERVER_KEY} -- \"{exe}\" --db \"{db}\""),
        });
    }
    match codex_probe(&exe, &db).map_err(unexpected)? {
        McpClientStatus::Installed => return Ok(()),
        McpClientStatus::NotInstalled => {}
        McpClientStatus::Diverged if replace => {}
        _ => return Err(unexpected("Registration changed; check again before replacing it.".into())),
    }
    let run = run_client_cli("codex", &["mcp", "add", SERVER_KEY, "--", &exe, "--db", &db])
        .map_err(|e| unexpected(e.to_string()))?;
    if run.exit_code != 0 {
        return Err(unexpected(run.text()));
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn disconnect_listen_codex() -> Result<(), String> {
    let run = run_client_cli("codex", &["mcp", "remove", SERVER_KEY]).map_err(|e| e.to_string())?;
    if run.exit_code == 0 { Ok(()) } else { Err(run.text()) }
}

#[cfg(test)]
#[test]
fn codex_checks_transport_arguments_and_enabled_state() {
    let exe = r"C:\Program Files\Kiword\server.exe";
    let db = r"C:\My data\listen.db";
    let mut entry = serde_json::json!({
        "enabled": true, "transport": {"type":"stdio", "command":exe, "args":["--db", db]}
    });
    assert_eq!(codex_entry_status(&entry, exe, db), McpClientStatus::Installed);
    assert_eq!(codex_entry_status(&entry, exe, "other.db"), McpClientStatus::Diverged);
    entry["enabled"] = false.into();
    assert_eq!(codex_entry_status(&entry, exe, db), McpClientStatus::Diverged);
}

/// Per-client MCP connection status snapshot for the settings UI (design D3,
/// FR-16): each supported client reports whether the kiword-listen entry is
/// registered, so the UI can render the correct action (connect vs
/// disconnect).
#[tauri::command]
#[specta::specta]
pub async fn get_mcp_status(app: AppHandle) -> Result<McpStatusSnapshot, ClaudeConnectError> {
    let (exe, db) = expected_server_paths(&app)?;
    let (exe, db) = (exe.display().to_string(), db.display().to_string());
    let config_path = claude_desktop_config_path(&app)?;
    let workbuddy_config = workbuddy_config_path(&app)?;
    let home = app.path().home_dir().ok();
    let desktop_present = home.as_ref()
        .is_some_and(|home| listen_skill_management::clients::detect(home).claude_desktop);
    let workbuddy_present = home.as_ref()
        .is_some_and(|home| listen_skill_management::clients::detect(home).workbuddy);
    Ok(McpStatusSnapshot {
        codex: codex_probe(&exe, &db).unwrap_or(McpClientStatus::Unavailable),
        claude_desktop: if desktop_present { claude_desktop_status_at(&config_path, &exe, &db) } else { McpClientStatus::Unavailable },
        claude_code: claude_code_status_with(&real_cli_runner, &exe, &db),
        workbuddy: if workbuddy_present { claude_desktop_status_at(&workbuddy_config, &exe, &db) } else { McpClientStatus::Unavailable },
    })
}

/// Manual MCP values a user copies into a client that has no writable MCP
/// config (FR-16). Mirrors the exact fields such clients ask for in their
/// "add custom connector" form.
#[derive(Debug, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct McpManualConfig {
    /// Server name to enter in the client, e.g. `kiword-listen`.
    pub server_name: String,
    /// Transport type label the client expects for a local command.
    pub transport: String,
    /// Absolute path of the MCP server executable.
    pub command: String,
    /// Arguments passed to the command (`--db`, absolute listen.db path).
    pub args: Vec<String>,
}

/// Read-only: the manual configuration for clients that cannot be configured
/// by code. Reuses the same expected paths as the automated clients so the
/// copyable values never drift from what kiword itself would write.
#[tauri::command]
#[specta::specta]
pub fn get_mcp_manual_config(app: AppHandle) -> Result<McpManualConfig, ClaudeConnectError> {
    let (exe, db) = expected_server_paths(&app)?;
    Ok(McpManualConfig {
        server_name: SERVER_KEY.to_string(),
        transport: "stdio".to_string(),
        command: exe.display().to_string(),
        args: vec!["--db".to_string(), db.display().to_string()],
    })
}

#[cfg(test)]
mod claude_code_tests {
    use super::*;
    use std::cell::RefCell;

    const EXE: &str = "C:\\Program Files\\Kiword\\kiword-listen-mcp-server.exe";
    const DB: &str = "C:\\Users\\u\\AppData\\Roaming\\kiword\\listen.db";

    /// Builds the expected recorded argv of one invocation.
    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// Records every CLI invocation and replays canned responses in order;
    /// an unexpected extra invocation fails the test.
    struct ScriptedRunner {
        calls: RefCell<Vec<Vec<String>>>,
        responses: Vec<CliRun>,
    }

    impl ScriptedRunner {
        fn respond(&self, args: &[&str]) -> std::io::Result<CliRun> {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|s| s.to_string()).collect());
            let index = self.calls.borrow().len() - 1;
            self.responses
                .get(index)
                .cloned()
                .ok_or_else(|| std::io::Error::other("unexpected extra CLI invocation"))
        }

        fn recorded(&self) -> Vec<Vec<String>> {
            self.calls.borrow().clone()
        }
    }

    #[test]
    fn connect_when_missing_spawns_add_as_argv_vector() {
        let runner = ScriptedRunner {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                // mcp get: our key is not registered yet.
                CliRun {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: "No MCP server named \"kiword-listen\". Configured servers: \n".into(),
                },
                // mcp add: success.
                CliRun {
                    exit_code: 0,
                    stdout: "Added stdio MCP server kiword-listen to user config\n".into(),
                    stderr: String::new(),
                },
            ],
        };
        let result = connect_claude_code_with(&|args: &[&str]| runner.respond(args), EXE, DB, false)
            .expect("connect must succeed");
        assert_eq!(result.scope, "user");
        assert_eq!(result.server_exe_path, EXE);
        assert_eq!(result.db_path, DB);
        assert_eq!(
            runner.recorded(),
            vec![
                argv(&["mcp", "get", SERVER_KEY]),
                argv(&[
                    "mcp",
                    "add",
                    "--scope",
                    "user",
                    SERVER_KEY,
                    "--",
                    EXE,
                    "--db",
                    DB
                ]),
            ]
        );
    }

    #[test]
    fn connect_identical_entry_is_idempotent_without_rewrites() {
        let runner = ScriptedRunner {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                // mcp get: identical entry, rendered exactly like the CLI does.
                CliRun {
                    exit_code: 0,
                    stdout: format!(
                        "kiword-listen:\n  Scope: User config (available in all your projects)\n  \
                         Status: \u{2714} Connected\n  Type: stdio\n  Command: {EXE}\n  Args: \
                         --db {DB}\n  Environment:\n"
                    ),
                    stderr: String::new(),
                },
            ],
        };
        connect_claude_code_with(&|args: &[&str]| runner.respond(args), EXE, DB, false)
            .expect("idempotent reconnect must succeed");
        assert_eq!(runner.recorded(), vec![argv(&["mcp", "get", SERVER_KEY])]);
    }

    #[test]
    fn connect_diverged_entry_is_replaced_remove_then_add() {
        let runner = ScriptedRunner {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                // mcp get: entry exists but points somewhere else.
                CliRun {
                    exit_code: 0,
                    stdout: format!(
                        "kiword-listen:\n  Scope: User config (available in all your projects)\n  \
                         Status: \u{2714} Connected\n  Type: stdio\n  Command: C:\\old\\server.exe\
                         \n  Args: --db C:\\old\\listen.db\n  Environment:\n"
                    ),
                    stderr: String::new(),
                },
                // mcp remove (replace step): success.
                CliRun {
                    exit_code: 0,
                    stdout: "Removed MCP server kiword-listen from user config\n".into(),
                    stderr: String::new(),
                },
                // mcp add: success.
                CliRun {
                    exit_code: 0,
                    stdout: "Added stdio MCP server kiword-listen to user config\n".into(),
                    stderr: String::new(),
                },
            ],
        };
        connect_claude_code_with(&|args: &[&str]| runner.respond(args), EXE, DB, true)
            .expect("diverged replacement must succeed");
        assert_eq!(
            runner.recorded(),
            vec![
                argv(&["mcp", "get", SERVER_KEY]),
                argv(&["mcp", "remove", SERVER_KEY, "-s", "user"]),
                argv(&[
                    "mcp",
                    "add",
                    "--scope",
                    "user",
                    SERVER_KEY,
                    "--",
                    EXE,
                    "--db",
                    DB
                ]),
            ]
        );
    }

    #[test]
    fn parse_rendered_entry_handles_real_cli_output() {
        let output = "kiword-listen:\n  Scope: User config (available in all your projects)\n  \
                      Status: \u{2718} Failed to connect\n  Issue: -32000: MCP error -32000: \
                      Connection closed\n  Type: stdio\n  Command: C:\\Program Files\\Probe \
                      App\\tool.exe\n  Args: --db C:\\probe data\\listen.db\n  Environment:\n";
        let entry = parse_rendered_entry(output).expect("real output must parse");
        assert_eq!(entry.command, "C:\\Program Files\\Probe App\\tool.exe");
        assert_eq!(entry.args, "--db C:\\probe data\\listen.db");
        // Defensive parse: no Command/Args lines means None, never a guess.
        assert!(parse_rendered_entry("kiword-listen:\n  Scope: User config\n").is_none());
    }

    #[test]
    fn missing_cli_maps_to_manual_guidance_error() {
        let runner = |_args: &[&str]| -> std::io::Result<CliRun> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "claude CLI not found on PATH",
            ))
        };
        match connect_claude_code_with(&runner, EXE, DB, false) {
            Err(ClaudeCodeError::CliUnavailable { manual_command }) => assert_eq!(
                manual_command,
                format!("claude mcp add --scope user {SERVER_KEY} -- \"{EXE}\" --db \"{DB}\"")
            ),
            other => panic!("expected CliUnavailable, got {other:?}"),
        }
    }

    #[test]
    fn unexpected_cli_failure_surfaces_as_cli_failed() {
        let runner = ScriptedRunner {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                // mcp get: fails with something other than "not registered".
                CliRun {
                    exit_code: 2,
                    stdout: String::new(),
                    stderr: "config file corrupted\n".into(),
                },
            ],
        };
        match connect_claude_code_with(&|args: &[&str]| runner.respond(args), EXE, DB, false) {
            Err(ClaudeCodeError::CliFailed { operation, message }) => {
                assert_eq!(operation, "mcp get");
                assert_eq!(message, "config file corrupted");
            }
            other => panic!("expected CliFailed, got {other:?}"),
        }
    }

    #[test]
    fn disconnect_registered_entry_succeeds() {
        let runner = ScriptedRunner {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                // mcp remove: success.
                CliRun {
                    exit_code: 0,
                    stdout: "Removed MCP server kiword-listen from user config\n".into(),
                    stderr: String::new(),
                },
            ],
        };
        let result = disconnect_claude_code_with(&|args: &[&str]| runner.respond(args))
            .expect("disconnect must succeed");
        assert_eq!(result.scope, "user");
        assert_eq!(
            runner.recorded(),
            vec![argv(&["mcp", "remove", SERVER_KEY, "-s", "user"])]
        );
    }

    #[test]
    fn disconnect_unregistered_entry_is_idempotent_success() {
        let runner = ScriptedRunner {
            calls: RefCell::new(Vec::new()),
            responses: vec![
                // mcp remove: the CLI reports the key is not registered; the
                // flow must still succeed (design D4).
                CliRun {
                    exit_code: 1,
                    stdout: String::new(),
                    stderr: "No MCP server named \"kiword-listen\" in user scope\n".into(),
                },
            ],
        };
        let result = disconnect_claude_code_with(&|args: &[&str]| runner.respond(args))
            .expect("disconnecting a missing entry must stay a no-op success");
        assert_eq!(result.scope, "user");
        assert_eq!(
            runner.recorded(),
            vec![argv(&["mcp", "remove", SERVER_KEY, "-s", "user"])]
        );
    }

    #[test]
    fn disconnect_without_cli_maps_to_manual_guidance_error() {
        let runner = |_args: &[&str]| -> std::io::Result<CliRun> {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "claude CLI not found on PATH",
            ))
        };
        match disconnect_claude_code_with(&runner) {
            Err(ClaudeCodeError::CliUnavailable { manual_command }) => assert_eq!(
                manual_command,
                format!("claude mcp remove {SERVER_KEY} -s user")
            ),
            other => panic!("expected CliUnavailable, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod claude_desktop_disconnect_tests {
    use super::*;

    /// Writes a config file into a fresh tempdir and returns its path.
    fn config_in_tempdir(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let path = dir.path().join("claude_desktop_config.json");
        std::fs::write(&path, text).expect("config must be writable");
        (dir, path)
    }

    #[test]
    fn disconnect_removes_only_own_entry() {
        let (dir, path) = config_in_tempdir(
            r#"{
  "mcpServers": {
    "kiword-listen": {
      "command": "C:\\old\\server.exe",
      "args": ["--db", "C:\\old\\listen.db"]
    },
    "user-own": {
      "command": "C:\\tools\\other.exe",
      "args": []
    }
  }
}"#,
        );
        let result =
            disconnect_claude_desktop_at(&path).expect("disconnect must succeed");
        assert_eq!(result.config_path, path.display().to_string());

        let after: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let servers = after
            .get("mcpServers")
            .and_then(|s| s.as_object())
            .expect("mcpServers must remain");
        assert!(!servers.contains_key(SERVER_KEY), "our entry must be gone");
        assert!(
            servers.contains_key("user-own"),
            "unrelated entries must survive"
        );
        drop(dir);
    }

    #[test]
    fn disconnect_missing_entry_is_noop_success() {
        let original = r#"{"mcpServers": {"user-own": {"command": "C:\\tools\\other.exe"}}}"#;
        let (dir, path) = config_in_tempdir(original);
        disconnect_claude_desktop_at(&path)
            .expect("missing-entry removal must be a no-op success");
        // File untouched: no write happened.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        drop(dir);
    }

    #[test]
    fn disconnect_missing_config_file_is_noop_success() {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let path = dir.path().join("absent.json");
        let result = disconnect_claude_desktop_at(&path)
            .expect("absent config must be a no-op success");
        assert_eq!(result.config_path, path.display().to_string());
        assert!(!path.exists(), "no config file must be created");
        drop(dir);
    }

    #[test]
    fn disconnect_corrupt_config_fails_loudly() {
        let (dir, path) = config_in_tempdir("not json at all");
        match disconnect_claude_desktop_at(&path) {
            Err(ClaudeConnectError::InvalidConfig {
                config_path: reported,
                ..
            }) => assert_eq!(reported, path.display().to_string()),
            other => panic!("expected InvalidConfig, got {other:?}"),
        }
        // Corrupt file untouched.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "not json at all"
        );
        drop(dir);
    }
}

#[cfg(test)]
mod claude_status_tests {
    use super::*;

    const EXE: &str = "C:\\Program Files\\Kiword\\kiword-listen-mcp-server.exe";
    const DB: &str = "C:\\Users\\u\\AppData\\Roaming\\kiword\\listen.db";

    /// Writes a config file into a fresh tempdir and returns its path.
    fn config_in_tempdir(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let path = dir.path().join("claude_desktop_config.json");
        std::fs::write(&path, text).expect("config must be writable");
        (dir, path)
    }

    /// Builds a CLI runner that always returns the given canned response.
    fn cli_responding_with(run: CliRun) -> impl Fn(&[&str]) -> std::io::Result<CliRun> {
        move |_args: &[&str]| Ok(run.clone())
    }

    /// A runner whose spawn fails like a missing `claude` binary.
    fn cli_missing() -> impl Fn(&[&str]) -> std::io::Result<CliRun> {
        |_args: &[&str]| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "claude CLI not found on PATH",
            ))
        }
    }

    #[test]
    fn desktop_missing_config_file_reports_not_installed() {
        let dir = tempfile::tempdir().expect("tempdir must be creatable");
        let path = dir.path().join("absent.json");
        assert_eq!(
            claude_desktop_status_at(&path, EXE, DB),
            McpClientStatus::NotInstalled
        );
        drop(dir);
    }

    #[test]
    fn desktop_entry_without_key_reports_not_installed() {
        let (dir, path) =
            config_in_tempdir(r#"{"mcpServers": {"other": {"command": "C:\\x.exe"}}}"#);
        assert_eq!(
            claude_desktop_status_at(&path, EXE, DB),
            McpClientStatus::NotInstalled
        );
        drop(dir);
    }

    #[test]
    fn desktop_identical_entry_reports_installed() {
        // Build the JSON via serde so backslashes in the Windows paths are
        // escaped the way a real config file would store them.
        let config = serde_json::json!({
            "mcpServers": {
                SERVER_KEY: {
                    "command": EXE,
                    "args": ["--db", DB],
                }
            }
        });
        let (dir, path) = config_in_tempdir(&config.to_string());
        assert_eq!(
            claude_desktop_status_at(&path, EXE, DB),
            McpClientStatus::Installed
        );
        drop(dir);
    }

    #[test]
    fn desktop_diverged_entry_reports_diverged() {
        let (dir, path) = config_in_tempdir(
            r#"{"mcpServers": {"kiword-listen": {"command": "C:\\old\\server.exe"}}}"#,
        );
        assert_eq!(
            claude_desktop_status_at(&path, EXE, DB),
            McpClientStatus::Diverged
        );
        drop(dir);
    }

    #[test]
    fn desktop_corrupt_config_reports_unavailable() {
        let (dir, path) = config_in_tempdir("not json at all");
        assert_eq!(
            claude_desktop_status_at(&path, EXE, DB),
            McpClientStatus::Unavailable
        );
        drop(dir);
    }

    #[test]
    fn desktop_malformed_mcp_servers_reports_unavailable() {
        let (dir, path) = config_in_tempdir(r#"{"mcpServers": [1, 2]}"#);
        assert_eq!(
            claude_desktop_status_at(&path, EXE, DB),
            McpClientStatus::Unavailable
        );
        drop(dir);
    }

    #[test]
    fn claude_code_missing_entry_reports_not_installed() {
        let runner = cli_responding_with(CliRun {
            exit_code: 1,
            stdout: String::new(),
            stderr: "No MCP server named \"kiword-listen\". Configured servers: \n".into(),
        });
        assert_eq!(
            claude_code_status_with(&runner, EXE, DB),
            McpClientStatus::NotInstalled
        );
    }

    #[test]
    fn claude_code_identical_entry_reports_installed() {
        let runner = cli_responding_with(CliRun {
            exit_code: 0,
            stdout: format!(
                "kiword-listen:\n  Scope: User config (available in all your projects)\n  \
                 Status: \u{2714} Connected\n  Type: stdio\n  Command: {EXE}\n  Args: \
                 --db {DB}\n  Environment:\n"
            ),
            stderr: String::new(),
        });
        assert_eq!(
            claude_code_status_with(&runner, EXE, DB),
            McpClientStatus::Installed
        );
    }

    #[test]
    fn claude_code_diverged_entry_reports_diverged() {
        let runner = cli_responding_with(CliRun {
            exit_code: 0,
            stdout: format!(
                "kiword-listen:\n  Scope: User config (available in all your projects)\n  \
                 Status: \u{2714} Connected\n  Type: stdio\n  Command: C:\\old\\server.exe\n  \
                 Args: --db C:\\old\\listen.db\n  Environment:\n"
            ),
            stderr: String::new(),
        });
        assert_eq!(
            claude_code_status_with(&runner, EXE, DB),
            McpClientStatus::Diverged
        );
    }

    #[test]
    fn claude_code_unparseable_output_reports_diverged_not_installed() {
        // Defensive parse (design D3): output without Command/Args lines can
        // never be reported as installed.
        let runner = cli_responding_with(CliRun {
            exit_code: 0,
            stdout: "kiword-listen:\n  Scope: User config\n".into(),
            stderr: String::new(),
        });
        assert_eq!(
            claude_code_status_with(&runner, EXE, DB),
            McpClientStatus::Diverged
        );
    }

    #[test]
    fn claude_code_missing_cli_reports_unavailable() {
        assert_eq!(
            claude_code_status_with(&cli_missing(), EXE, DB),
            McpClientStatus::Unavailable
        );
    }

    #[test]
    fn claude_code_unexpected_cli_failure_reports_unavailable() {
        let runner = cli_responding_with(CliRun {
            exit_code: 2,
            stdout: String::new(),
            stderr: "config file corrupted\n".into(),
        });
        assert_eq!(
            claude_code_status_with(&runner, EXE, DB),
            McpClientStatus::Unavailable
        );
    }
}
