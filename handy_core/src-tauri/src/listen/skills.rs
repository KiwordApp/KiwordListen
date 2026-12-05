use listen_skill_management::{clients, managed::Managed, release::ReleaseStore};
use serde_json::Value;
use std::sync::OnceLock;
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex;

static ACCESS: Mutex<()> = Mutex::const_new(());
static RELEASE: OnceLock<ReleaseStore> = OnceLock::new();
fn store(app: &AppHandle) -> Result<Managed, String> {
    let profile = app.path().home_dir().map_err(|e| e.to_string())?;
    Ok(Managed {
        root: clients::skills_dir(&profile),
        data: app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("skill-management"),
    })
}
// Second install root for Claude Code (~/.claude/skills). Journal, records,
// and staging live in their own data subdirectory so the two stores' failure
// domains stay isolated.
fn claude_code_store(app: &AppHandle) -> Result<Managed, String> {
    let profile = app.path().home_dir().map_err(|e| e.to_string())?;
    Ok(Managed {
        root: clients::claude_code_skills_dir(&profile),
        data: app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("skill-management")
            .join("claude-code"),
    })
}
fn shared_store(app: &AppHandle) -> Result<Managed, String> {
    let data = store(app)?.data.join("shared");
    Ok(Managed { root: data.join("skills"), data })
}
fn local_links(app: &AppHandle) -> Result<listen_skill_management::local_links::LocalLinks, String> {
    let profile = app.path().home_dir().map_err(|e| e.to_string())?;
    let shared = shared_store(app)?;
    Ok(listen_skill_management::local_links::LocalLinks {
        shared: shared.root,
        state: shared.data.join("links.json"),
        targets: [("codex".into(), clients::skills_dir(&profile)),
            ("claude-code".into(), clients::claude_code_skills_dir(&profile))].into_iter().collect(),
    })
}
fn custom_store(app: &AppHandle) -> Result<listen_skill_management::custom::CustomStore, String> {
    let shared = shared_store(app)?;
    Ok(listen_skill_management::custom::CustomStore { root: shared.root, state: shared.data.join("custom.json") })
}
fn mcp_status(app: &AppHandle, agent: &str) -> &'static str {
    let path = if agent == "claude" {
        super::claude_connect::store_claude_package_dir(app)
            .map(|p| p.join("LocalCache/Roaming/Claude"))
            .or_else(|| app.path().config_dir().ok().map(|p| p.join("Claude")))
            .map(|p| p.join("claude_desktop_config.json"))
    } else {
        std::env::var_os("CODEX_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| app.path().home_dir().ok().map(|p| p.join(".codex")))
            .map(|p| p.join("config.toml"))
    };
    let Some(path) = path else { return "unknown" };
    let source = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return "unconfigured",
        Err(_) => return "unknown",
    };
    let configured = if agent == "claude" {
        let Ok(value) = serde_json::from_str::<Value>(&source) else {
            return "unknown";
        };
        value
            .pointer("/mcpServers/kiword-listen")
            .is_some_and(Value::is_object)
    } else {
        let Ok(value) = source.parse::<toml::Table>() else {
            return "unknown";
        };
        value
            .get("mcp_servers")
            .and_then(|v| v.get("kiword-listen"))
            .is_some()
    };
    if configured {
        "configured"
    } else {
        "unconfigured"
    }
}
fn releases(m: &Managed) -> Result<&'static ReleaseStore, String> {
    if RELEASE.get().is_none() {
        let _ = RELEASE.set(ReleaseStore::new(m.data.join("catalog.json"))?);
    }
    RELEASE.get().ok_or("release store unavailable".into())
}
#[derive(serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SkillSnapshot {
    cache: Option<listen_skill_management::release::Cache>,
    records: listen_skill_management::records::Records,
    intact: Vec<String>,
    updates: Vec<String>,
    new_zips: Vec<String>,
    registrations: std::collections::BTreeMap<String, SkillRegistration>,
    clients: clients::Clients,
    mcp: std::collections::BTreeMap<String, String>,
    custom_skills: Vec<listen_skill_management::custom::CustomSkill>,
}

/// Registration state of one skill across the three agent targets.
#[derive(Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SkillRegistration {
    codex: bool,
    codex_intact: bool,
    claude_export: bool,
    claude_code: bool,
    claude_code_intact: bool,
    codex_linked: bool,
    claude_code_linked: bool,
}

/// Pure mapping from the two install roots' records and integrity sets to the
/// per-target registration view reported in the snapshot. Filesystem-free so
/// it can be unit-tested without an AppHandle.
fn registration(
    id: &str,
    codex: &listen_skill_management::records::Records,
    codex_intact: &[String],
    claude_code: &listen_skill_management::records::Records,
    claude_code_intact: &[String],
) -> SkillRegistration {
    SkillRegistration {
        codex: codex.codex.contains_key(id),
        codex_intact: codex_intact.iter().any(|s| s == id),
        claude_export: codex.claude_exports.contains_key(id),
        claude_code: claude_code.codex.contains_key(id),
        claude_code_intact: claude_code_intact.iter().any(|s| s == id),
        codex_linked: false,
        claude_code_linked: false,
    }
}
#[tauri::command]
#[specta::specta]
pub async fn read_listen_skill_prompt(
    app: AppHandle,
    id: String,
    version: String,
) -> Result<String, String> {
    let m = store(&app)?;
    let release = releases(&m)?;
    let skill = release.cached().and_then(|c| {
        c.catalog
            .skills
            .into_iter()
            .find(|s| s.id == id && s.version == version)
    });
    {
        let _guard = ACCESS.lock().await;
        let records = m.records()?;
        if let Some(r) = records.codex.get(&id).filter(|r| {
            r.skill.version == version
                && skill.as_ref().is_none_or(|s| s.sha256 == r.skill.sha256)
                && m.intact(r)
        }) {
            return std::fs::read_to_string(m.root.join(&r.skill.id).join("SKILL.md"))
                .map_err(|e| e.to_string());
        }
        let shared = shared_store(&app)?;
        if let Some(r) = shared.records()?.codex.get(&id).filter(|r| {
            r.skill.version == version
                && skill.as_ref().is_none_or(|s| s.sha256 == r.skill.sha256)
                && shared.intact(r)
        }) {
            return std::fs::read_to_string(shared.root.join(&r.skill.id).join("SKILL.md"))
                .map_err(|e| e.to_string());
        }
        if let Some(r) = records.claude_exports.get(&id).filter(|r| {
            r.skill.version == version && skill.as_ref().is_none_or(|s| s.sha256 == r.skill.sha256)
        }) {
            if let Ok(bytes) = std::fs::read(&r.location) {
                if let Ok(pkg) = listen_skill_management::package::Package::verify(&r.skill, bytes)
                {
                    return pkg.skill_markdown();
                }
            }
        }
    }
    let skill = skill.ok_or("Skill version unavailable")?;
    release.package(&skill).await?.skill_markdown()
}
#[tauri::command]
#[specta::specta]
pub async fn listen_skill_snapshot(app: AppHandle) -> Result<SkillSnapshot, String> {
    let _guard = ACCESS.lock().await;
    let m = store(&app)?;
    m.recover()?;
    let cc = claude_code_store(&app)?;
    cc.recover()?;
    let links = local_links(&app)?;
    m.recover_migration(&links)?;
    cc.recover_migration(&links)?;
    let mut records = m.records()?;
    let mut cc_records = cc.records()?;
    let shared = shared_store(&app)?;
    shared.recover()?;
    let shared_records = shared.records()?;
    let custom_skills = custom_store(&app)?.list()?;
    for (client, destination) in [("codex", &mut records.codex), ("claude-code", &mut cc_records.codex)] {
        for id in links.ids(client)? {
            if let Some(r) = shared_records.codex.get(&id) {
                destination.entry(id).or_insert_with(|| r.clone());
            }
        }
    }
    let intact = records
        .codex
        .values()
        .filter(|r| m.intact(r) || (shared.intact(r) && links.intact(&r.skill.id, "codex")))
        .map(|r| r.skill.id.clone())
        .collect::<Vec<_>>();
    let claude_code_intact = cc_records
        .codex
        .values()
        .filter(|r| cc.intact(r) || (shared.intact(r) && links.intact(&r.skill.id, "claude-code")))
        .map(|r| r.skill.id.clone())
        .collect::<Vec<_>>();
    let cache = releases(&m)?.cached();
    let updates = cache
        .as_ref()
        .map(|c| {
            records
                .codex
                .values()
                .filter(|r| {
                    matches!(
                        r.availability(&c.catalog, false, intact.contains(&r.skill.id)),
                        listen_skill_management::records::Availability::Update
                    )
                })
                .map(|r| r.skill.id.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let new_zips = cache
        .as_ref()
        .map(|c| {
            records
                .claude_exports
                .values()
                .filter(|r| {
                    matches!(
                        r.availability(&c.catalog, true, true),
                        listen_skill_management::records::Availability::NewZip
                    )
                })
                .map(|r| r.skill.id.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut ids: Vec<String> = records.codex.keys().cloned().collect();
    ids.extend(records.claude_exports.keys().cloned());
    ids.extend(cc_records.codex.keys().cloned());
    ids.extend(custom_skills.keys().cloned());
    ids.sort();
    ids.dedup();
    let codex_link_ids = links.ids("codex")?;
    let claude_link_ids = links.ids("claude-code")?;
    let registrations = ids
        .into_iter()
        .map(|id| {
            (
                id.clone(),
                {
                    let mut state = registration(&id, &records, &intact, &cc_records, &claude_code_intact);
                    state.codex_linked = links.intact(&id, "codex");
                    state.claude_code_linked = links.intact(&id, "claude-code");
                    if custom_skills.contains_key(&id) {
                        state.codex = codex_link_ids.contains(&id);
                        state.codex_intact = links.intact(&id, "codex");
                        state.claude_code = claude_link_ids.contains(&id);
                        state.claude_code_intact = links.intact(&id, "claude-code");
                    }
                    state
                },
            )
        })
        .collect();
    Ok(SkillSnapshot {
        cache,
        records,
        intact,
        updates,
        new_zips,
        registrations,
        clients: clients::detect(),
        mcp: ["codex", "claude"]
            .into_iter()
            .map(|a| (a.to_owned(), mcp_status(&app, a).to_owned()))
            .collect(),
        custom_skills: custom_skills.into_values().collect(),
    })
}
#[tauri::command]
#[specta::specta]
pub async fn save_listen_custom_skill(app: AppHandle, skill: listen_skill_management::custom::CustomSkill) -> Result<(), String> {
    let _guard = ACCESS.lock().await;
    let custom = custom_store(&app)?;
    if !custom.list()?.contains_key(&skill.id) {
        let shared = shared_store(&app)?;
        if shared.records()?.codex.contains_key(&skill.id)
            || releases(&store(&app)?)?.cached().is_some_and(|c| c.catalog.skills.iter().any(|s| s.id == skill.id)) {
            return Err("skill name conflicts with an official skill".into());
        }
    }
    custom.put(skill)
}
#[tauri::command]
#[specta::specta]
pub async fn refresh_listen_skills(app: AppHandle) -> Result<(), String> {
    releases(&store(&app)?)?.refresh().await.map(|_| ())
}
#[tauri::command]
#[specta::specta]
pub async fn manage_listen_skill(app: AppHandle, id: String, action: String) -> Result<(), String> {
    let _guard = ACCESS.lock().await;
    let m = match action.as_str() {
        "install-claude-code" | "uninstall-claude-code" => claude_code_store(&app)?,
        _ => store(&app)?,
    };
    m.recover()?;
    m.recover_migration(&local_links(&app)?)?;
    if matches!(action.as_str(), "uninstall" | "uninstall-claude-code") {
        let client = if action == "uninstall" { "codex" } else { "claude-code" };
        let links = local_links(&app)?;
        if links.ids(client)?.contains(&id) {
            return links.unregister(&id, client);
        }
        let r = m.records()?.codex.remove(&id).ok_or("unmanaged skill")?;
        return m.change(&r.skill, None);
    }
    if action.as_str() == "remove-export" {
        return m.remove_export(&id);
    }
    if custom_store(&app)?.list()?.contains_key(&id) {
        let client = match action.as_str() {
            "install" => "codex",
            "install-claude-code" => "claude-code",
            _ => return Err("unsupported custom skill action".into()),
        };
        return local_links(&app)?.register(&id, client);
    }
    let client = clients::detect();
    match action.as_str() {
        "install" if client.codex_cli || client.codex_desktop => {}
        "install-claude-code" if client.claude_code => {}
        "export" if client.claude_desktop => {}
        _ => return Err("client unavailable".into()),
    }
    let release = releases(&store(&app)?)?;
    let skill = release
        .cached()
        .and_then(|c| c.catalog.skills.into_iter().find(|s| s.id == id))
        .ok_or("skill unavailable")?;
    let agent = match action.as_str() {
        "export" => "claude",
        "install-claude-code" => "claude-code",
        _ => "codex",
    };
    if !skill.agents.iter().any(|a| a == agent) {
        return Err("unsupported agent".into());
    }
    let package = release.package(&skill).await?;
    if action == "export" {
        m.export(&skill, &package).map(|_| ())
    } else {
        let shared = shared_store(&app)?;
        shared.recover()?;
        shared.change(&skill, Some(&package))?;
        let links = local_links(&app)?;
        if m.records()?.codex.contains_key(&id) {
            m.migrate(&id, agent, &links)
        } else {
            links.register(&id, agent)
        }
    }
}

#[tauri::command]
#[specta::specta]
pub async fn open_listen_skill_agent(app: AppHandle, agent: String) -> Result<(), String> {
    if !matches!(agent.as_str(), "codex" | "claude") {
        return Err("unknown client".into());
    }
    #[cfg(windows)]
    {
        use std::{os::windows::process::CommandExt, process::Command};
        if agent == "claude" {
            if let Some(package) = super::claude_connect::store_claude_package_dir(&app) {
                let family = package
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or("invalid package name")?;
                return Command::new("explorer.exe")
                    .arg(format!("shell:AppsFolder\\{family}!Claude"))
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| e.to_string());
            }
            let exe = app
                .path()
                .local_data_dir()
                .map_err(|e| e.to_string())?
                .join("AnthropicClaude/claude.exe");
            return Command::new(exe)
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string());
        }
        let output = Command::new("powershell.exe")
            .creation_flags(0x08000000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-StartApps | Select-Object -ExpandProperty AppID",
            ])
            .output()
            .map_err(|e| e.to_string())?;
        let list = String::from_utf8_lossy(&output.stdout);
        let id = list
            .lines()
            .find(|s| s.to_ascii_lowercase().starts_with("openai.codex_"))
            .ok_or("desktop client unavailable")?;
        Command::new("explorer.exe")
            .arg(format!("shell:AppsFolder\\{id}"))
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let name = if agent == "codex" { "Codex" } else { "Claude" };
        std::process::Command::new("open")
            .args(["-a", name])
            .status()
            .map_err(|e| e.to_string())
            .and_then(|s| {
                if s.success() {
                    Ok(())
                } else {
                    Err("open client manually".into())
                }
            })
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = app;
        Err("open client manually".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use listen_skill_management::{Skill, records::Record};

    fn record(id: &str) -> Record {
        Record {
            skill: Skill {
                id: id.into(),
                version: "1.0.0".into(),
                name: id.into(),
                description: String::new(),
                category: String::new(),
                group: String::new(),
                agents: vec!["codex".into()],
                mcp: Vec::new(),
                url: String::new(),
                sha256: String::new(),
            },
            location: "unused".into(),
            files: Default::default(),
        }
    }

    #[test]
    fn registration_distinguishes_targets_for_one_skill() {
        // Spec scenario: the same skill is installed for Codex (intact) and
        // exported for Claude but not installed for Claude Code.
        let mut codex = listen_skill_management::records::Records::default();
        codex.codex.insert("recap".into(), record("recap"));
        codex
            .claude_exports
            .insert("recap".into(), record("recap"));
        let claude_code = listen_skill_management::records::Records::default();
        assert_eq!(
            registration("recap", &codex, &["recap".into()], &claude_code, &[]),
            SkillRegistration {
                codex: true,
                codex_intact: true,
                claude_export: true,
                claude_code: false,
                claude_code_intact: false,
                codex_linked: false,
                claude_code_linked: false,
            }
        );
    }

    #[test]
    fn registration_reports_claude_code_state() {
        let codex = listen_skill_management::records::Records::default();
        let mut claude_code = listen_skill_management::records::Records::default();
        claude_code.codex.insert("recap".into(), record("recap"));
        // Registered for Claude Code but modified on disk (not intact).
        let reg = registration("recap", &codex, &[], &claude_code, &[]);
        assert!(reg.claude_code);
        assert!(!reg.claude_code_intact);
        assert!(!reg.codex);
        assert!(!reg.claude_export);
        // Unregistered ids report false everywhere.
        let none = registration("other", &codex, &[], &claude_code, &["recap".into()]);
        assert!(!none.codex && !none.claude_code && !none.claude_export);
    }
}
