use serde::Serialize;
use std::{
    env,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize, specta::Type)]
pub struct Clients {
    pub codex_cli: bool,
    pub codex_desktop: bool,
    pub claude_desktop: bool,
    /// Claude Code CLI (`claude` on PATH), the registration channel for the
    /// user-scope MCP entry and the `~/.claude/skills` install target.
    pub claude_code: bool,
}

pub fn skills_dir(profile: &Path) -> PathBuf {
    profile.join(".agents").join("skills")
}

/// Claude Code discovers personal skills in `~/.claude/skills` by convention.
pub fn claude_code_skills_dir(profile: &Path) -> PathBuf {
    profile.join(".claude").join("skills")
}

pub fn detect() -> Clients {
    let paths = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    let (codex, claude) = desktop_apps();
    #[cfg(windows)]
    let claude = claude
        || env::var_os("LOCALAPPDATA").is_some_and(|p| {
            PathBuf::from(p)
                .join("AnthropicClaude/claude.exe")
                .is_file()
        });
    inspect(paths, codex, claude)
}
fn inspect(paths: Vec<PathBuf>, codex: bool, claude: bool) -> Clients {
    let cli_names: &[&str] = if cfg!(windows) {
        &["codex.exe", "codex.cmd"]
    } else {
        &["codex"]
    };
    let claude_names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    let on_path = |names: &[&str]| {
        paths
            .iter()
            .any(|p| names.iter().any(|n| p.join(n).is_file()))
    };
    Clients {
        codex_cli: on_path(cli_names),
        codex_desktop: codex,
        claude_desktop: claude,
        claude_code: on_path(claude_names),
    }
}

#[cfg(windows)]
fn desktop_apps() -> (bool, bool) {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new("powershell.exe")
        .creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Get-StartApps | Select-Object -ExpandProperty AppID",
        ])
        .output()
        .ok()
        .filter(|v| v.status.success())
        .map(|v| String::from_utf8_lossy(&v.stdout).to_ascii_lowercase())
        .unwrap_or_default();
    (
        output.lines().any(|id| id.starts_with("openai.codex_")),
        output.lines().any(|id| {
            id.starts_with("claudepbc.claude_")
                || id == "com.squirrel.claude.claude"
                || id.starts_with("claude_")
        }),
    )
}
#[cfg(not(windows))]
fn desktop_apps() -> (bool, bool) {
    (
        Path::new("/Applications/Codex.app").is_dir(),
        Path::new("/Applications/Claude.app").is_dir(),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_client_checks_and_redetection() {
        let temp = tempfile::tempdir().unwrap();
        let paths = vec![temp.path().to_owned()];
        let missing = inspect(paths.clone(), false, false);
        assert!(!missing.codex_cli);
        assert!(!missing.claude_code);
        let desktop = inspect(paths.clone(), true, false);
        assert!(desktop.codex_desktop && !desktop.codex_cli);
        assert!(!desktop.claude_code && !desktop.claude_desktop);
        std::fs::write(
            temp.path()
                .join(if cfg!(windows) { "codex.cmd" } else { "codex" }),
            [],
        )
        .unwrap();
        let cli = inspect(paths.clone(), false, false);
        assert!(cli.codex_cli && !cli.codex_desktop);
        // Claude Code CLI presence is detected independently of the Codex
        // CLI and of Claude Desktop.
        std::fs::write(
            temp.path()
                .join(if cfg!(windows) { "claude.cmd" } else { "claude" }),
            [],
        )
        .unwrap();
        let found = inspect(paths, false, false);
        assert!(found.codex_cli && found.claude_code && !found.claude_desktop);
        assert_eq!(
            skills_dir(temp.path()),
            temp.path().join(".agents").join("skills")
        );
        assert_eq!(
            claude_code_skills_dir(temp.path()),
            temp.path().join(".claude").join("skills")
        );
    }
}
