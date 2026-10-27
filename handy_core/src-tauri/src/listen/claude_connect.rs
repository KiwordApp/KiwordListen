// One-click Claude Desktop connection (FR-16).
//
// The command's ONLY job is to merge a `kiword-listen` entry into Claude
// Desktop's MCP config file; kiword never launches the MCP server process
// itself (design §6.3) — Claude Desktop pulls it up on demand over stdio.
// The write is idempotent: an already-identical entry is left untouched and
// no duplicate entry can ever be appended (FR-16 AC).

use std::path::PathBuf;

use serde_json::Value;
use tauri::{AppHandle, Manager};

/// Key under `mcpServers` in claude_desktop_config.json.
const SERVER_KEY: &str = "kiword-listen";
/// Name of the standalone MCP server binary shipped next to kiword.exe.
const SERVER_EXE: &str = "kiword-mcp-server.exe";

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
fn store_claude_package_dir(app: &AppHandle) -> Option<PathBuf> {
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

#[tauri::command]
#[specta::specta]
pub fn connect_listen_claude_desktop(
    app: AppHandle,
) -> Result<ClaudeConnectResult, ClaudeConnectError> {
    // Verify the sibling MCP server binary BEFORE touching Claude's config:
    // an incomplete install must fail without any side effect (FR-16).
    let exe_path = verified_server_exe_path()?;

    // The database location mirrors StorageManager::new: portable installs
    // keep data next to the exe, regular installs use the per-user app data
    // dir. The absolute path is passed via --db so the MCP server also works
    // for portable installs (it cannot re-derive portable layout itself).
    let db_path = crate::portable::app_data_dir(&app)
        .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
        .join("listen.db");

    // Claude Desktop reads the standard roaming config path, except the
    // Microsoft Store (MSIX) build whose config lives in the package's
    // virtualized LocalCache; prefer the package location when installed.
    let claude_dir = match store_claude_package_dir(&app) {
        Some(package) => package.join("LocalCache").join("Roaming").join("Claude"),
        None => app
            .path()
            .data_dir()
            .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?
            .join("Claude"),
    };
    let config_path = claude_dir.join("claude_desktop_config.json");
    let config_display = config_path.display().to_string();
    let exe_display = exe_path.display().to_string();
    let db_display = db_path.display().to_string();

    // A missing file is normal (first connect) and starts from an empty
    // object; an unparseable existing file must fail loudly instead of being
    // silently overwritten with the user's other MCP entries lost.
    let mut config: Value = match std::fs::read_to_string(&config_path) {
        Ok(text) if text.trim().is_empty() => serde_json::json!({}),
        Ok(text) => serde_json::from_str(&text).map_err(|e| ClaudeConnectError::InvalidConfig {
            config_path: config_display.clone(),
            message: e.to_string(),
        })?,
        Err(_) => serde_json::json!({}),
    };
    if !config.is_object() {
        return Err(ClaudeConnectError::InvalidConfig {
            config_path: config_display.clone(),
            message: "root is not a JSON object".into(),
        });
    }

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
        servers_obj.insert(SERVER_KEY.to_string(), entry);

        std::fs::create_dir_all(&claude_dir).map_err(|e| {
            ClaudeConnectError::ConfigWriteFailed {
                config_path: config_display.clone(),
                message: e.to_string(),
            }
        })?;
        let mut text = serde_json::to_string_pretty(&config)
            .map_err(|e| ClaudeConnectError::Unexpected { message: e.to_string() })?;
        text.push('\n');
        std::fs::write(&config_path, text).map_err(|e| {
            ClaudeConnectError::ConfigWriteFailed {
                config_path: config_display.clone(),
                message: e.to_string(),
            }
        })?;
    }

    Ok(ClaudeConnectResult {
        config_path: config_display,
        server_exe_path: exe_display,
        db_path: db_display,
    })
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

    // CREATE_NO_WINDOW: do not flash a console window for spawned helpers.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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
