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
    /// Claude Code is present if the CLI is on PATH, the `~/.claude` directory
    /// or native CLI installation exists, or Claude Desktop is detected.
    /// Its Code tab reads the same `~/.claude/skills`. This field does not
    /// guarantee that the `claude` CLI is on PATH.
    pub claude_code: bool,
    /// WorkBuddy is a desktop app that keeps its profile in `~/.workbuddy`;
    /// its skills live in `~/.workbuddy/skills`.
    pub workbuddy: bool,
}

pub fn skills_dir(profile: &Path) -> PathBuf {
    profile.join(".agents").join("skills")
}

/// Claude Code discovers personal skills in `~/.claude/skills` by convention.
pub fn claude_code_skills_dir(profile: &Path) -> PathBuf {
    profile.join(".claude").join("skills")
}

/// WorkBuddy reads user-level skills from `~/.workbuddy/skills`.
pub fn workbuddy_skills_dir(profile: &Path) -> PathBuf {
    profile.join(".workbuddy").join("skills")
}

/// Detects supported clients using the environment and the supplied home directory.
pub fn detect(home: &Path) -> Clients {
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
    inspect(paths, home, codex, claude)
}
fn inspect(paths: Vec<PathBuf>, home: &Path, codex: bool, claude_desktop: bool) -> Clients {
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
    let native_install = home.join(".local").join("bin")
        .join(if cfg!(windows) { "claude.exe" } else { "claude" });
    Clients {
        codex_cli: on_path(cli_names),
        codex_desktop: codex,
        claude_desktop,
        claude_code: on_path(claude_names)
            || home.join(".claude").is_dir()
            || native_install.is_file()
            || claude_desktop,
        // WorkBuddy has no CLI; a populated profile directory is the only
        // signal it is installed.
        workbuddy: home.join(".workbuddy").is_dir(),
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
        let home = tempfile::tempdir().unwrap();
        let paths = vec![temp.path().to_owned()];
        let missing = inspect(paths.clone(), home.path(), false, false);
        assert!(!missing.codex_cli);
        assert!(!missing.claude_code);
        assert!(!missing.workbuddy);
        let desktop = inspect(paths.clone(), home.path(), true, false);
        assert!(desktop.codex_desktop && !desktop.codex_cli);
        assert!(!desktop.claude_code && !desktop.claude_desktop);
        std::fs::write(
            temp.path()
                .join(if cfg!(windows) { "codex.cmd" } else { "codex" }),
            [],
        )
        .unwrap();
        let cli = inspect(paths.clone(), home.path(), false, false);
        assert!(cli.codex_cli && !cli.codex_desktop);
        // Claude Code CLI presence is detected independently of the Codex
        // CLI and of Claude Desktop.
        std::fs::write(
            temp.path()
                .join(if cfg!(windows) { "claude.cmd" } else { "claude" }),
            [],
        )
        .unwrap();
        let found = inspect(paths, home.path(), false, false);
        assert!(found.codex_cli && found.claude_code && !found.claude_desktop);
        assert_eq!(
            skills_dir(temp.path()),
            temp.path().join(".agents").join("skills")
        );
        assert_eq!(
            claude_code_skills_dir(temp.path()),
            temp.path().join(".claude").join("skills")
        );
        // WorkBuddy is detected from its profile directory alone.
        std::fs::create_dir(home.path().join(".workbuddy")).unwrap();
        let workbuddy = inspect(vec![temp.path().to_owned()], home.path(), false, false);
        assert!(workbuddy.workbuddy);
        assert_eq!(
            workbuddy_skills_dir(temp.path()),
            temp.path().join(".workbuddy").join("skills")
        );
    }

    #[test]
    fn claude_code_is_detected_from_any_source() {
        use std::fs;
        let home = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let detected = |desktop| inspect(vec![bin.path().to_owned()], home.path(), false, desktop).claude_code;
        assert!(!detected(false));
        assert!(detected(true));

        let config = home.path().join(".claude");
        fs::write(&config, []).unwrap();
        assert!(!detected(false));
        fs::remove_file(&config).unwrap();
        fs::create_dir(&config).unwrap();
        assert!(detected(false));
        fs::remove_dir(&config).unwrap();

        let native_bin = home.path().join(".local").join("bin");
        fs::create_dir_all(&native_bin).unwrap();
        let native = native_bin.join(if cfg!(windows) { "claude.exe" } else { "claude" });
        fs::write(&native, []).unwrap();
        assert!(detected(false));
        fs::remove_file(native).unwrap();

        let names: &[&str] = if cfg!(windows) { &["claude.cmd", "claude.exe"] } else { &["claude"] };
        for name in names {
            let cli = bin.path().join(name);
            fs::write(&cli, []).unwrap();
            assert!(detected(false));
            fs::remove_file(cli).unwrap();
        }
        assert!(!detected(false));
    }
}
