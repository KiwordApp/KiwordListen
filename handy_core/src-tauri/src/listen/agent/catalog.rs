//! First-release agent catalog (design D7).
//!
//! Catalog entries are data: identity, transport, launch spec, minimum
//! versions, and install/login guidance. Availability detection lives in
//! `availability.rs`; adapters consume the launch specs.
//!
//! Claude Code and Codex keep their native transports (`claude-sdk` and
//! `codex-app-server`) and are deliberately not ACP entries. The ACP launch
//! specs below are adapted from the MIT-licensed Orca project
//! (<https://github.com/stablyai/orca>), `ACP_LAUNCH_SPECS`.

use serde::{Deserialize, Serialize};
use specta::Type;

/// Protocol transport an agent is driven through (design D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "kebab-case")]
pub enum AgentTransport {
    /// Claude Code print mode with stream-json frames.
    ClaudeSdk,
    /// Codex JSON-RPC over stdio (`codex app-server`).
    CodexAppServer,
    /// Agent Client Protocol, NDJSON JSON-RPC over stdio.
    Acp,
}

impl AgentTransport {
    /// Stable wire/database label (`agent_session_agents.transport`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeSdk => "claude-sdk",
            Self::CodexAppServer => "codex-app-server",
            Self::Acp => "acp",
        }
    }
}

/// Permission policy one turn runs under (modeled on Orca's chat modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "kebab-case")]
pub enum AgentPermissionMode {
    /// Ask before edits and commands the agent's settings don't allow.
    Ask,
    /// Approve file edits and file commands; ask for the rest.
    AcceptEdits,
    /// Let the agent review approval requests on the user's behalf.
    Auto,
    /// Never ask; full tool access.
    FullAccess,
}

/// One environment variable a protocol process must be started with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentEnvVar {
    pub key: String,
    pub value: String,
}

/// Launch specification for one agent protocol process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentLaunchSpec {
    /// Executable name resolved on PATH.
    pub command: String,
    /// Base arguments passed at process start.
    pub args: Vec<String>,
    /// Extra environment variables for the child process.
    pub env: Vec<AgentEnvVar>,
}

/// One catalog entry as shown in the picker and consumed by the adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogEntry {
    /// Stable agent id stored with sessions and messages.
    pub id: String,
    /// Human-readable agent name.
    pub display_name: String,
    /// Icon key the UI maps to a local asset.
    pub icon_key: String,
    /// Protocol transport used to drive the agent.
    pub transport: AgentTransport,
    /// Process launch spec.
    pub launch: AgentLaunchSpec,
    /// Ascending release floors; empty means no version gate.
    pub minimum_versions: Vec<String>,
    /// Command line that installs the CLI.
    pub install_guidance: String,
    /// Command line that signs the CLI in.
    pub login_guidance: String,
    /// Permission modes the agent supports, in menu order; always includes Ask.
    pub permission_modes: Vec<AgentPermissionMode>,
}

/// One selectable model reported for an installed agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelOption {
    /// Value passed to the agent's protocol to select this model.
    pub id: String,
    /// Human-readable model name.
    pub label: String,
    /// Optional one-line description from the agent's catalog.
    pub description: Option<String>,
    /// Whether the agent uses this model by default.
    pub is_default: bool,
}

/// All supported agents in display order.
pub fn catalog() -> Vec<AgentCatalogEntry> {
    vec![
        claude(),
        codex(),
        gemini(),
        opencode(),
        qwen_code(),
        copilot(),
        cursor(),
        kimi(),
        kiro(),
        qoder_cn(),
        codebuddy(),
        dsh(),
    ]
}

/// Looks up one catalog entry by its stable id.
pub fn find(id: &str) -> Option<AgentCatalogEntry> {
    catalog().into_iter().find(|entry| entry.id == id)
}

fn launch(command: &str, args: &[&str], env: &[(&str, &str)]) -> AgentLaunchSpec {
    AgentLaunchSpec {
        command: command.to_string(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        env: env
            .iter()
            .map(|(key, value)| AgentEnvVar {
                key: key.to_string(),
                value: value.to_string(),
            })
            .collect(),
    }
}

/// Platform-appropriate installer line: the official PowerShell script on
/// Windows, the POSIX installer elsewhere.
fn install_line(windows_script: &str, posix_command: &str) -> String {
    if cfg!(windows) {
        format!(
            "powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \"irm {windows_script} | iex\""
        )
    } else {
        posix_command.to_string()
    }
}

fn claude() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "claude".to_string(),
        display_name: "Claude Code".to_string(),
        icon_key: "claude".to_string(),
        transport: AgentTransport::ClaudeSdk,
        launch: launch(
            "claude",
            &["-p", "--output-format", "stream-json", "--verbose"],
            &[],
        ),
        // No verified floor: the installed 2.1.x CLI is the tested baseline.
        minimum_versions: Vec::new(),
        install_guidance: install_line(
            "https://claude.ai/install.ps1",
            "curl -fsSL https://claude.ai/install.sh | bash",
        ),
        login_guidance: "claude auth login".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Auto,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn codex() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "codex".to_string(),
        display_name: "Codex".to_string(),
        icon_key: "codex".to_string(),
        transport: AgentTransport::CodexAppServer,
        launch: launch("codex", &["app-server"], &[]),
        // No verified floor: the installed 0.175.x CLI is the tested baseline.
        minimum_versions: Vec::new(),
        install_guidance: install_line(
            "https://chatgpt.com/codex/install.ps1",
            "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        ),
        login_guidance: "codex login".to_string(),
        // Codex has no edits-only mode; Orca offers the same three modes.
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::Auto,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn gemini() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "gemini".to_string(),
        display_name: "Gemini CLI".to_string(),
        icon_key: "gemini".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `GEMINI_LAUNCH_SPEC` (MIT). The approval-mode
        // flag pins per-request approvals regardless of a saved default.
        launch: launch(
            "gemini",
            &["--acp", "--approval-mode", "default"],
            &[("NO_BROWSER", "true")],
        ),
        // 0.68.0 finishes replaying a loaded session before answering
        // `session/load`; earlier releases keep replaying after it.
        minimum_versions: vec!["0.68.0".to_string()],
        install_guidance: "npm install -g @google/gemini-cli".to_string(),
        login_guidance: "gemini (then /auth)".to_string(),
        // ACP agents only distinguish asking from auto-approving requests.
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn opencode() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "opencode".to_string(),
        display_name: "OpenCode".to_string(),
        icon_key: "opencode".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `openCodeLaunchSpec` (MIT).
        launch: launch(
            "opencode",
            &["acp"],
            &[
                ("OPENCODE_CLIENT", "acp"),
                ("OPENCODE_ENABLE_QUESTION_TOOL", "false"),
            ],
        ),
        // Verified release lines: 1.18.31 and 2.0.14.
        minimum_versions: vec!["1.18.31".to_string(), "2.0.14".to_string()],
        install_guidance: "npm install -g opencode-ai".to_string(),
        login_guidance: "opencode auth login".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn qwen_code() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "qwen-code".to_string(),
        display_name: "Qwen Code".to_string(),
        icon_key: "qwen".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `QWEN_CODE_LAUNCH_SPEC` (MIT).
        launch: launch("qwen", &["--acp"], &[]),
        // 0.16.0 added the auto approval mode.
        minimum_versions: vec!["0.16.0".to_string()],
        install_guidance: install_line(
            "https://qwen-code-assets.oss-cn-hangzhou.aliyuncs.com/installation/install-qwen-standalone.ps1",
            "curl -fsSL https://qwen-code-assets.oss-cn-hangzhou.aliyuncs.com/installation/install-qwen-standalone.sh | bash",
        ),
        login_guidance: "qwen (then /auth)".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn copilot() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "copilot".to_string(),
        display_name: "GitHub Copilot".to_string(),
        icon_key: "copilot".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `COPILOT_LAUNCH_SPEC` (MIT).
        launch: launch("copilot", &["--acp"], &[]),
        // Earlier ACP sessions ran without the enterprise's managed settings.
        minimum_versions: vec!["1.0.88".to_string()],
        install_guidance: "curl -fsSL https://gh.io/copilot-install | bash".to_string(),
        login_guidance: "copilot login".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn cursor() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "cursor".to_string(),
        display_name: "Cursor".to_string(),
        icon_key: "cursor".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `CURSOR_LAUNCH_SPEC` (MIT).
        launch: launch("cursor-agent", &["--disable-auto-update", "acp"], &[]),
        // Legacy calendar builds (2026.x) and unified 2.x builds have separate
        // floors, mirroring Orca's `cursorMinimumVersion`.
        minimum_versions: vec!["2.0.13".to_string(), "2026.10.21".to_string()],
        install_guidance: "curl https://cursor.com/install -fsS | bash".to_string(),
        login_guidance: "cursor-agent login".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn kimi() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "kimi".to_string(),
        display_name: "Kimi Code".to_string(),
        icon_key: "kimi".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `KIMI_LAUNCH_SPEC` (MIT).
        // A staged update would otherwise replace the binary when a turn starts.
        launch: launch(
            "kimi",
            &["acp"],
            &[("KIMI_CODE_NO_AUTO_UPDATE", "1")],
        ),
        // 2.5.0 stopped failing initialize during startup.
        minimum_versions: vec!["2.5.0".to_string()],
        install_guidance: "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash"
            .to_string(),
        login_guidance: "kimi login".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn kiro() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "kiro".to_string(),
        display_name: "Kiro".to_string(),
        icon_key: "kiro".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `KIRO_LAUNCH_SPEC` (MIT). The v2 engine speaks
        // another protocol, so Full access approves each permission request.
        launch: launch(
            "kiro-cli",
            &["acp", "--agent-engine", "v3", "--auth-method", "cli"],
            &[],
        ),
        // The oldest release checked live.
        minimum_versions: vec!["3.1.0".to_string()],
        install_guidance: "curl -fsSL https://cli.kiro.dev/install | bash".to_string(),
        login_guidance: "kiro-cli login".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn qoder_cn() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "qoder-cn".to_string(),
        display_name: "Qoder CLI China".to_string(),
        icon_key: "qoder-cn".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `QODER_CN_LAUNCH_SPEC` (MIT).
        launch: launch("qoderclicn", &["--acp"], &[]),
        minimum_versions: Vec::new(),
        install_guidance: install_line(
            "https://qoder.com.cn/install.ps1",
            "curl -fsSL https://qoder.com.cn/install | bash",
        ),
        login_guidance: "qoderclicn (then /login)".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn codebuddy() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "codebuddy".to_string(),
        display_name: "CodeBuddy".to_string(),
        icon_key: "codebuddy".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `CODEBUDDY_LAUNCH_SPEC` (MIT).
        launch: launch("codebuddy", &["--acp"], &[]),
        // 2.121.0 added the Full Access mode.
        minimum_versions: vec!["2.121.0".to_string()],
        install_guidance: "npm install -g @tencent-ai/codebuddy-code".to_string(),
        login_guidance: "codebuddy (then /login)".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

fn dsh() -> AgentCatalogEntry {
    AgentCatalogEntry {
        id: "dsh".to_string(),
        display_name: "DeepSeek Harness".to_string(),
        icon_key: "dsh".to_string(),
        transport: AgentTransport::Acp,
        // Adapted from Orca's `DSH_LAUNCH_SPEC` (MIT).
        launch: launch("dsh", &["--profile", "acp"], &[]),
        // The oldest release serving ACP chats.
        minimum_versions: vec!["0.2.0".to_string()],
        install_guidance: "npm install -g @deepseek-ai/dsh".to_string(),
        // `dsh web` opens the local models & credentials UI; DEEPSEEK_API_KEY also works.
        login_guidance: "dsh web (or set DEEPSEEK_API_KEY)".to_string(),
        permission_modes: vec![
            AgentPermissionMode::Ask,
            AgentPermissionMode::FullAccess,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_has_required_fields_and_unique_ids() {
        let entries = catalog();
        assert!(entries.len() >= 5);

        let mut ids: Vec<&str> = Vec::new();
        for entry in &entries {
            assert!(!entry.id.is_empty(), "empty id");
            assert!(
                !entry.display_name.is_empty(),
                "empty name for {}",
                entry.id
            );
            assert!(!entry.icon_key.is_empty(), "empty icon for {}", entry.id);
            assert!(
                entry
                    .permission_modes
                    .contains(&AgentPermissionMode::Ask),
                "missing ask permission mode for {}",
                entry.id
            );
            assert!(
                !entry.launch.command.is_empty(),
                "empty command for {}",
                entry.id
            );
            assert!(
                !entry.install_guidance.is_empty(),
                "empty install guidance for {}",
                entry.id
            );
            assert!(
                !entry.login_guidance.is_empty(),
                "empty login guidance for {}",
                entry.id
            );
            ids.push(&entry.id);
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), entries.len(), "duplicate catalog ids");
    }

    #[test]
    fn claude_and_codex_keep_native_transports_and_acp_set_is_listed() {
        let claude = find("claude").expect("claude entry");
        assert_eq!(claude.transport, AgentTransport::ClaudeSdk);
        let codex = find("codex").expect("codex entry");
        assert_eq!(codex.transport, AgentTransport::CodexAppServer);

        for id in [
            "gemini",
            "opencode",
            "qwen-code",
            "copilot",
            "cursor",
            "kimi",
            "kiro",
            "qoder-cn",
            "codebuddy",
            "dsh",
        ] {
            let entry = find(id).unwrap_or_else(|| panic!("missing {id}"));
            assert_eq!(entry.transport, AgentTransport::Acp);
            assert!(!entry.launch.args.is_empty(), "missing ACP args for {id}");
        }
        assert!(find("unknown").is_none());
    }

    #[test]
    fn transport_labels_match_wire_names() {
        assert_eq!(AgentTransport::ClaudeSdk.as_str(), "claude-sdk");
        assert_eq!(AgentTransport::CodexAppServer.as_str(), "codex-app-server");
        assert_eq!(AgentTransport::Acp.as_str(), "acp");
    }
}
