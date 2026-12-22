use listen_skill_management::{
    clients, local_links::LocalLinks, managed::Managed, package::Package,
    records::{Availability, Records}, release::ReleaseStore, Catalog, Skill,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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
// Third install root for WorkBuddy (~/.workbuddy/skills), isolated the same
// way as the Claude Code store.
fn workbuddy_store(app: &AppHandle) -> Result<Managed, String> {
    let profile = app.path().home_dir().map_err(|e| e.to_string())?;
    Ok(Managed {
        root: clients::workbuddy_skills_dir(&profile),
        data: app
            .path()
            .app_data_dir()
            .map_err(|e| e.to_string())?
            .join("skill-management")
            .join("workbuddy"),
    })
}
fn shared_store(app: &AppHandle) -> Result<Managed, String> {
    let data = store(app)?.data.join("shared");
    Ok(Managed { root: data.join("skills"), data })
}
// User-owned Skills live outside application data so another agent can be
// granted access to this folder and edit them into the user's own versions.
fn custom_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app
        .path()
        .home_dir()
        .map_err(|e| e.to_string())?
        .join("kiword")
        .join("listen")
        .join("skills"))
}
fn local_links(app: &AppHandle) -> Result<listen_skill_management::local_links::LocalLinks, String> {
    let profile = app.path().home_dir().map_err(|e| e.to_string())?;
    let shared = shared_store(app)?;
    Ok(listen_skill_management::local_links::LocalLinks {
        shared: shared.root,
        custom: custom_dir(app)?,
        state: shared.data.join("links.json"),
        targets: [("codex".into(), clients::skills_dir(&profile)),
            ("claude-code".into(), clients::claude_code_skills_dir(&profile)),
            ("workbuddy".into(), clients::workbuddy_skills_dir(&profile))].into_iter().collect(),
    })
}
fn custom_store(app: &AppHandle) -> Result<listen_skill_management::custom::CustomStore, String> {
    Ok(listen_skill_management::custom::CustomStore {
        root: custom_dir(app)?,
        state: store(app)?.data.join("custom.json"),
    })
}
fn client_store(app: &AppHandle, client: &str) -> Result<Managed, String> {
    match client {
        "codex" => store(app),
        "claude-code" => claude_code_store(app),
        "workbuddy" => workbuddy_store(app),
        _ => Err("unknown client".into()),
    }
}
fn mcp_status(app: &AppHandle, agent: &str) -> &'static str {
    let path = if agent == "claude" {
        super::claude_connect::store_claude_package_dir(app)
            .map(|p| p.join("LocalCache/Roaming/Claude"))
            .or_else(|| app.path().config_dir().ok().map(|p| p.join("Claude")))
            .map(|p| p.join("claude_desktop_config.json"))
    } else if agent == "workbuddy" {
        app.path()
            .home_dir()
            .ok()
            .map(|p| p.join(".workbuddy").join("mcp.json"))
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
    // Codex stores its MCP servers as TOML; Claude Desktop and WorkBuddy both
    // use the same `mcpServers` JSON shape.
    let configured = if agent == "codex" {
        let Ok(value) = source.parse::<toml::Table>() else {
            return "unknown";
        };
        value
            .get("mcp_servers")
            .and_then(|v| v.get("kiword-listen"))
            .is_some()
    } else {
        let Ok(value) = serde_json::from_str::<Value>(&source) else {
            return "unknown";
        };
        value
            .pointer("/mcpServers/kiword-listen")
            .is_some_and(Value::is_object)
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
    /// Folder holding the user's own Skills as plain files. Another agent can
    /// be pointed at it to edit and improve them, so the UI shows this path as
    /// a hint instead of hardcoding it.
    custom_dir: String,
}

/// Registration state of one skill across the four agent targets.
#[derive(Debug, PartialEq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SkillRegistration {
    codex: bool,
    codex_intact: bool,
    claude_export: bool,
    claude_code: bool,
    claude_code_intact: bool,
    workbuddy: bool,
    workbuddy_intact: bool,
    codex_linked: bool,
    claude_code_linked: bool,
    workbuddy_linked: bool,
    codex_update: bool,
    claude_code_update: bool,
    workbuddy_update: bool,
    codex_resettable: bool,
    claude_code_resettable: bool,
    workbuddy_resettable: bool,
}

/// Pure mapping from the three install roots' records and integrity sets to
/// the per-target registration view reported in the snapshot. Filesystem-free
/// so it can be unit-tested without an AppHandle.
fn registration(
    id: &str,
    codex: &Records,
    codex_intact: &[String],
    claude_code: &Records,
    claude_code_intact: &[String],
    workbuddy: &Records,
    workbuddy_intact: &[String],
    codex_update: bool,
    claude_code_update: bool,
    workbuddy_update: bool,
) -> SkillRegistration {
    SkillRegistration {
        codex: codex.codex.contains_key(id),
        codex_intact: codex_intact.iter().any(|s| s == id),
        claude_export: codex.claude_exports.contains_key(id),
        claude_code: claude_code.codex.contains_key(id),
        claude_code_intact: claude_code_intact.iter().any(|s| s == id),
        workbuddy: workbuddy.codex.contains_key(id),
        workbuddy_intact: workbuddy_intact.iter().any(|s| s == id),
        codex_linked: false,
        claude_code_linked: false,
        workbuddy_linked: false,
        codex_update,
        claude_code_update,
        workbuddy_update,
        codex_resettable: false,
        claude_code_resettable: false,
        workbuddy_resettable: false,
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
struct InstalledTarget {
    agent: &'static str,
    store: Managed,
    records: Records,
    intact: Vec<String>,
    link_ids: BTreeSet<String>,
    legacy_changed: BTreeSet<String>,
    shared_changed_and_linked: BTreeSet<String>,
}

impl InstalledTarget {
    fn reset_kinds(&self, id: &str) -> Vec<&'static str> {
        reset_kinds(
            self.agent,
            self.legacy_changed.contains(id),
            self.shared_changed_and_linked.contains(id),
        )
    }
}

struct Installed {
    codex: InstalledTarget,
    claude_code: InstalledTarget,
    workbuddy: InstalledTarget,
    shared: Managed,
    links: LocalLinks,
}

fn reset_kinds(agent: &'static str, legacy_changed: bool, shared_changed_and_linked: bool) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    if legacy_changed {
        kinds.push(agent);
    }
    if shared_changed_and_linked {
        kinds.push("shared");
    }
    kinds
}

impl Installed {
    fn target(&self, agent: &str) -> Result<&InstalledTarget, String> {
        match agent {
            "codex" => Ok(&self.codex),
            "claude-code" => Ok(&self.claude_code),
            "workbuddy" => Ok(&self.workbuddy),
            _ => Err("unknown client".into()),
        }
    }

    fn update_targets(&self, catalog: &Catalog) -> UpdateTargets {
        update_targets(
            catalog,
            &self.codex.records,
            &self.codex.intact,
            &self.claude_code.records,
            &self.claude_code.intact,
            &self.workbuddy.records,
            &self.workbuddy.intact,
        )
    }
}

fn load_installed(app: &AppHandle) -> Result<Installed, String> {
    load_installed_for(app, None)
}

// During a per-skill transaction, only hash files belonging to the planned id.
fn load_installed_for(app: &AppHandle, only_id: Option<&str>) -> Result<Installed, String> {
    let m = store(app)?;
    m.recover()?;
    let cc = claude_code_store(app)?;
    cc.recover()?;
    let wb = workbuddy_store(app)?;
    wb.recover()?;
    let links = local_links(app)?;
    m.recover_migration(&links)?;
    cc.recover_migration(&links)?;
    wb.recover_migration(&links)?;
    let shared = shared_store(app)?;
    shared.recover()?;
    let mut shared_records = shared.records()?;
    if let Some(id) = only_id {
        shared_records.codex.retain(|key, _| key == id);
    }
    let shared_changed: BTreeSet<_> = shared_records.codex.iter()
        .filter(|(_, r)| !shared.intact(r))
        .map(|(id, _)| id.clone())
        .collect();
    let load_target = |store: Managed, agent: &'static str| -> Result<InstalledTarget, String> {
        let mut records = store.records()?;
        if let Some(id) = only_id {
            records.codex.retain(|key, _| key == id);
        }
        let legacy_ids: BTreeSet<_> = records.codex.keys().cloned().collect();
        let link_ids: BTreeSet<_> = links.ids(agent)?.into_iter()
            .filter(|key| only_id.is_none_or(|id| key == id))
            .collect();
        for id in &link_ids {
            // A forked Skill is linked to its user-owned copy, not to the
            // official one, so the official record must not be merged in.
            if links.user_owned(id) {
                continue;
            }
            if let Some(r) = shared_records.codex.get(id) {
                records.codex.entry(id.clone()).or_insert_with(|| r.clone());
            }
        }
        let mut legacy_changed = BTreeSet::new();
        let mut intact = Vec::new();
        for (id, r) in &records.codex {
            if store.intact(r) {
                intact.push(r.skill.id.clone());
                continue;
            }
            let shared_intact = if legacy_ids.contains(id) {
                legacy_changed.insert(id.clone());
                // A legacy record takes precedence in the merged view.
                links.intact(id, agent) && shared.intact(r)
            } else {
                !shared_changed.contains(id) && links.intact(id, agent)
            };
            if shared_intact {
                intact.push(r.skill.id.clone());
            }
        }
        let shared_changed_and_linked = link_ids.intersection(&shared_changed).cloned().collect();
        Ok(InstalledTarget {
            agent, store, records, intact, link_ids, legacy_changed, shared_changed_and_linked,
        })
    };
    let codex = load_target(m, "codex")?;
    let claude_code = load_target(cc, "claude-code")?;
    let workbuddy = load_target(wb, "workbuddy")?;
    Ok(Installed { codex, claude_code, workbuddy, shared, links })
}

#[derive(Default)]
struct UpdateTargets {
    codex: Vec<String>,
    claude_code: Vec<String>,
    workbuddy: Vec<String>,
}

impl UpdateTargets {
    fn into_plan(self) -> BTreeMap<String, Vec<&'static str>> {
        let mut plan = BTreeMap::<_, Vec<_>>::new();
        for (agent, ids) in [
            ("codex", self.codex),
            ("claude-code", self.claude_code),
            ("workbuddy", self.workbuddy),
        ] {
            for id in ids {
                plan.entry(id).or_default().push(agent);
            }
        }
        plan
    }
}

fn update_targets(
    catalog: &Catalog,
    codex: &Records,
    codex_intact: &[String],
    claude_code: &Records,
    claude_code_intact: &[String],
    workbuddy: &Records,
    workbuddy_intact: &[String],
) -> UpdateTargets {
    let available = |records: &Records, intact: &[String]| {
        let mut ids: Vec<_> = records.codex.values()
            .filter(|r| {
                matches!(r.availability(catalog, false, intact.contains(&r.skill.id)), Availability::Update)
            })
            .map(|r| r.skill.id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    };
    UpdateTargets {
        codex: available(codex, codex_intact),
        claude_code: available(claude_code, claude_code_intact),
        workbuddy: available(workbuddy, workbuddy_intact),
    }
}

#[tauri::command]
#[specta::specta]
pub async fn listen_skill_snapshot(app: AppHandle) -> Result<SkillSnapshot, String> {
    let _guard = ACCESS.lock().await;
    let installed = load_installed(&app)?;
    let records = &installed.codex.records;
    let cc_records = &installed.claude_code.records;
    let wb_records = &installed.workbuddy.records;
    let links = &installed.links;
    let custom_skills = custom_store(&app)?.list()?;
    let cache = releases(&installed.codex.store)?.cached();
    let targets = cache.as_ref().map(|c| installed.update_targets(&c.catalog)).unwrap_or_default();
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
    ids.extend(wb_records.codex.keys().cloned());
    ids.extend(custom_skills.keys().cloned());
    ids.sort();
    ids.dedup();
    let codex_link_ids = &installed.codex.link_ids;
    let claude_link_ids = &installed.claude_code.link_ids;
    let workbuddy_link_ids = &installed.workbuddy.link_ids;
    let registrations = ids
        .into_iter()
        .map(|id| {
            (
                id.clone(),
                {
                    let mut state = registration(
                        &id, records, &installed.codex.intact, cc_records, &installed.claude_code.intact,
                        wb_records, &installed.workbuddy.intact,
                        targets.codex.contains(&id), targets.claude_code.contains(&id),
                        targets.workbuddy.contains(&id),
                    );
                    state.codex_resettable = !installed.codex.reset_kinds(&id).is_empty();
                    state.claude_code_resettable = !installed.claude_code.reset_kinds(&id).is_empty();
                    state.workbuddy_resettable = !installed.workbuddy.reset_kinds(&id).is_empty();
                    state.codex_linked = links.intact(&id, "codex");
                    state.claude_code_linked = links.intact(&id, "claude-code");
                    state.workbuddy_linked = links.intact(&id, "workbuddy");
                    if custom_skills.contains_key(&id) {
                        state.codex = codex_link_ids.contains(&id);
                        state.codex_intact = links.intact(&id, "codex");
                        state.claude_code = claude_link_ids.contains(&id);
                        state.claude_code_intact = links.intact(&id, "claude-code");
                        state.workbuddy = workbuddy_link_ids.contains(&id);
                        state.workbuddy_intact = links.intact(&id, "workbuddy");
                    }
                    state
                },
            )
        })
        .collect();
    let home = app.path().home_dir().map_err(|e| e.to_string())?;
    Ok(SkillSnapshot {
        cache,
        records: installed.codex.records,
        intact: installed.codex.intact,
        updates: targets.into_plan().into_keys().collect(),
        new_zips,
        registrations,
        clients: clients::detect(&home),
        mcp: ["codex", "claude", "workbuddy"]
            .into_iter()
            .map(|a| (a.to_owned(), mcp_status(&app, a).to_owned()))
            .collect(),
        custom_skills: custom_skills.into_values().collect(),
        custom_dir: custom_dir(&app)?.to_string_lossy().into_owned(),
    })
}
#[tauri::command]
#[specta::specta]
pub async fn save_listen_custom_skill(app: AppHandle, skill: listen_skill_management::custom::CustomSkill) -> Result<(), String> {
    let _guard = ACCESS.lock().await;
    let custom = custom_store(&app)?;
    if custom.list()?.contains_key(&skill.id) {
        return custom.put(skill);
    }
    listen_skill_management::custom::validate(&skill)?;
    let id = skill.id.clone();
    let links = local_links(&app)?;
    // A user-owned Skill reusing an official id (a fork) replaces the installed
    // official copy instead of shadowing a second install: take the official
    // copy out first, write the user-owned one, then reconnect the same clients.
    let mut installed = Vec::new();
    for client in ["codex", "claude-code", "workbuddy"] {
        let m = client_store(&app, client)?;
        m.recover()?;
        m.recover_migration(&links)?;
        let linked = links.ids(client)?.contains(&id);
        let legacy = m.records()?.codex.get(&id).cloned();
        if let Some(r) = &legacy {
            m.change(&r.skill, None)?;
        }
        if linked {
            links.unregister(&id, client)?;
        }
        if linked || legacy.is_some() {
            installed.push(client);
        }
    }
    custom.put(skill)?;
    for client in installed {
        links.register(&id, client)?;
    }
    Ok(())
}
/// Returns a forked Skill to the official catalog version: removes the
/// user-owned copy and reconnects every client to the official one.
#[tauri::command]
#[specta::specta]
pub async fn restore_listen_skill(app: AppHandle, id: String) -> Result<(), String> {
    let _guard = ACCESS.lock().await;
    let custom = custom_store(&app)?;
    if !custom.list()?.contains_key(&id) {
        return Err("unknown user skill".into());
    }
    let links = local_links(&app)?;
    let installed: Vec<_> = ["codex", "claude-code", "workbuddy"]
        .into_iter()
        .filter(|client| links.ids(client).is_ok_and(|ids| ids.contains(&id)))
        .collect();
    for client in &installed {
        links.unregister(&id, *client)?;
    }
    custom.remove(&id)?;
    // The official copy is left in place by a fork, so reconnecting is offline.
    if links.effective(&id).is_dir() {
        for client in installed {
            links.register(&id, client)?;
        }
    }
    Ok(())
}
#[tauri::command]
#[specta::specta]
pub async fn refresh_listen_skills(app: AppHandle) -> Result<(), String> {
    releases(&store(&app)?)?.refresh().await.map(|_| ())
}

fn gate_allows(action: &str, clients: &clients::Clients) -> bool {
    match action {
        // Claude Code and WorkBuddy are always offered: they are file-based
        // install roots that work even before the client is opened.
        "install-claude-code" | "install-workbuddy" => true,
        "install" => clients.codex_cli || clients.codex_desktop,
        "export" => clients.claude_desktop,
        _ => false,
    }
}

fn apply_package(app: &AppHandle, m: &Managed, skill: &Skill, package: &Package, agent: &str) -> Result<(), String> {
    let shared = shared_store(app)?;
    shared.recover()?;
    shared.change(skill, Some(package))?;
    let links = local_links(app)?;
    if m.records()?.codex.contains_key(&skill.id) {
        m.migrate(&skill.id, agent, &links)
    } else {
        links.register(&skill.id, agent)
    }
}

#[tauri::command]
#[specta::specta]
pub async fn manage_listen_skill(app: AppHandle, id: String, action: String) -> Result<(), String> {
    let _guard = ACCESS.lock().await;
    let m = match action.as_str() {
        "install-claude-code" | "uninstall-claude-code" => claude_code_store(&app)?,
        "install-workbuddy" | "uninstall-workbuddy" => workbuddy_store(&app)?,
        _ => store(&app)?,
    };
    m.recover()?;
    m.recover_migration(&local_links(&app)?)?;
    if matches!(action.as_str(), "uninstall" | "uninstall-claude-code" | "uninstall-workbuddy") {
        let client = match action.as_str() {
            "uninstall" => "codex",
            "uninstall-claude-code" => "claude-code",
            _ => "workbuddy",
        };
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
            "install-workbuddy" => "workbuddy",
            _ => return Err("unsupported custom skill action".into()),
        };
        return local_links(&app)?.register(&id, client);
    }
    if !matches!(action.as_str(), "install-claude-code" | "install-workbuddy") {
        let home = app.path().home_dir().map_err(|e| e.to_string())?;
        if !gate_allows(&action, &clients::detect(&home)) {
            return Err("client unavailable".into());
        }
    }
    let release = releases(&store(&app)?)?;
    let skill = release
        .cached()
        .and_then(|c| c.catalog.skills.into_iter().find(|s| s.id == id))
        .ok_or("skill unavailable")?;
    let agent = match action.as_str() {
        "export" => "claude",
        "install-claude-code" => "claude-code",
        "install-workbuddy" => "workbuddy",
        _ => "codex",
    };
    if !skill.agents.iter().any(|a| a == agent) {
        return Err("unsupported agent".into());
    }
    let package = release.package(&skill).await?;
    if action == "export" {
        m.export(&skill, &package).map(|_| ())
    } else {
        apply_package(&app, &m, &skill, &package, agent)
    }
}

/// A skill that could not be updated on every planned target.
#[derive(Debug, Default, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFailure {
    pub id: String,
    pub message: String,
}

/// Results of updating the installed official skills.
#[derive(Debug, Default, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct UpdateReport {
    pub updated: Vec<String>,
    pub failed: Vec<UpdateFailure>,
}

async fn update_one(app: &AppHandle, id: &str, planned: &[&str]) -> Result<bool, String> {
    let _guard = ACCESS.lock().await;
    let release = releases(&store(app)?)?;
    let Some(cache) = release.cached() else { return Ok(false) };
    let installed = load_installed_for(app, Some(id))?;
    let mut agents = installed.update_targets(&cache.catalog)
        .into_plan()
        .remove(id)
        .unwrap_or_default();
    agents.retain(|agent| planned.contains(agent));
    if agents.is_empty() {
        return Ok(false);
    }
    let skill = cache.catalog.skills.into_iter().find(|s| s.id == id).ok_or("skill unavailable")?;
    let package = release.package(&skill).await?;
    for agent in agents {
        let m = &installed.target(agent)?.store;
        m.recover()?;
        m.recover_migration(&installed.links)?;
        apply_package(app, m, &skill, &package, agent)?;
    }
    Ok(true)
}

/// Updates each eligible skill in a separate transaction using the cached catalog.
#[tauri::command]
#[specta::specta]
pub async fn update_listen_skills(app: AppHandle) -> Result<UpdateReport, String> {
    let mut report = UpdateReport::default();
    let plan = {
        let _guard = ACCESS.lock().await;
        let Some(cache) = releases(&store(&app)?)?.cached() else { return Ok(report) };
        load_installed(&app)?.update_targets(&cache.catalog).into_plan()
    };
    for (id, agents) in plan {
        match update_one(&app, &id, &agents).await {
            Ok(true) => report.updated.push(id),
            Ok(false) => {}
            Err(message) => report.failed.push(UpdateFailure { id, message }),
        }
    }
    Ok(report)
}

/// Paths of modified skill copies preserved during a reset.
#[derive(Debug, Default, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ResetReport {
    pub backups: Vec<String>,
}

/// Reinstalls an official skill after backing up its modified copies.
#[tauri::command]
#[specta::specta]
pub async fn reset_listen_skill(app: AppHandle, id: String, agent: String) -> Result<ResetReport, String> {
    let _guard = ACCESS.lock().await;
    if !matches!(agent.as_str(), "codex" | "claude-code" | "workbuddy") {
        return Err("unknown client".into());
    }
    if custom_store(&app)?.list()?.contains_key(&id) {
        return Err("custom skills cannot be reset".into());
    }
    let installed = load_installed(&app)?;
    let release = releases(&installed.codex.store)?;
    let skill = release.cached()
        .and_then(|c| c.catalog.skills.into_iter().find(|s| s.id == id))
        .ok_or("skill unavailable")?;
    if !skill.agents.contains(&agent) {
        return Err("unsupported agent".into());
    }
    let target = installed.target(&agent)?;
    let kinds = target.reset_kinds(&id);
    if kinds.is_empty() {
        return Err("nothing to reset".into());
    }
    let package = release.package(&skill).await?;
    let backup_dir = installed.codex.store.data.join("backups");
    let mut backups = Vec::new();
    let result = (|| {
        for kind in kinds {
            let m = if kind == "shared" { &installed.shared } else { &target.store };
            if let Some(path) = m.quarantine(&id, &backup_dir, kind)? {
                backups.push(path.display().to_string());
            }
        }
        apply_package(&app, &target.store, &skill, &package, &agent)
    })();
    result.map_err(|error| {
        if backups.is_empty() {
            error
        } else {
            format!("{error}; your previous files were moved to: {}", backups.join(", "))
        }
    })?;
    Ok(ResetReport { backups })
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
    use listen_skill_management::records::Record;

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
            registration(
                "recap", &codex, &["recap".into()], &claude_code, &[],
                &Records::default(), &[], true, false, false,
            ),
            SkillRegistration {
                codex: true,
                codex_intact: true,
                claude_export: true,
                claude_code: false,
                claude_code_intact: false,
                workbuddy: false,
                workbuddy_intact: false,
                codex_linked: false,
                claude_code_linked: false,
                workbuddy_linked: false,
                codex_update: true,
                claude_code_update: false,
                workbuddy_update: false,
                codex_resettable: false,
                claude_code_resettable: false,
                workbuddy_resettable: false,
            }
        );
    }

    #[test]
    fn registration_reports_claude_code_state() {
        let codex = listen_skill_management::records::Records::default();
        let mut claude_code = listen_skill_management::records::Records::default();
        claude_code.codex.insert("recap".into(), record("recap"));
        // Registered for Claude Code but modified on disk (not intact).
        let reg = registration(
            "recap", &codex, &[], &claude_code, &[],
            &Records::default(), &[], false, false, false,
        );
        assert!(reg.claude_code);
        assert!(!reg.claude_code_intact);
        assert!(!reg.codex);
        assert!(!reg.claude_export);
        assert!(!reg.codex_update && !reg.claude_code_update);
        // Unregistered ids report false everywhere.
        let none = registration(
            "other", &codex, &[], &claude_code, &["recap".into()],
            &Records::default(), &[], false, false, false,
        );
        assert!(!none.codex && !none.claude_code && !none.claude_export && !none.workbuddy);
    }

    fn catalog(versions: &[(&str, &str)]) -> Catalog {
        Catalog {
            schema_version: 1,
            categories: Vec::new(),
            skills: versions.iter().map(|&(id, version)| {
                let mut skill = record(id).skill;
                skill.version = version.into();
                skill.agents.push("claude-code".into());
                skill
            }).collect(),
        }
    }

    fn installs(ids: &[&str]) -> Records {
        let mut records = Records::default();
        for &id in ids {
            records.codex.insert(id.into(), record(id));
        }
        records
    }

    #[test]
    fn update_targets_reports_claude_code_only_installs() {
        let targets = update_targets(
            &catalog(&[("recap", "2.0.0")]), &Records::default(), &[],
            &installs(&["recap"]), &["recap".into()],
            &Records::default(), &[],
        );
        assert!(targets.codex.is_empty());
        assert_eq!(targets.claude_code, ["recap"]);
        assert!(targets.workbuddy.is_empty());
    }

    #[test]
    fn update_targets_reports_both_targets_for_a_shared_copy() {
        let records = installs(&["recap"]);
        let intact = ["recap".into()];
        let targets = update_targets(
            &catalog(&[("recap", "2.0.0")]), &records, &intact, &records, &intact,
            &Records::default(), &[],
        );
        assert_eq!(targets.codex, ["recap"]);
        assert_eq!(targets.claude_code, ["recap"]);
        let plan = targets.into_plan();
        assert_eq!(plan.len(), 1);
        assert_eq!(plan["recap"], ["codex", "claude-code"]);
    }

    #[test]
    fn update_targets_skips_changed_and_removed_skills() {
        let records = installs(&["changed", "removed", "current"]);
        let intact = ["removed".into(), "current".into()];
        let targets = update_targets(
            &catalog(&[("changed", "2.0.0"), ("current", "1.0.0")]),
            &records, &intact, &records, &intact,
            &Records::default(), &[],
        );
        assert!(targets.codex.is_empty() && targets.claude_code.is_empty());
    }

    #[test]
    fn update_targets_reports_workbuddy_only_installs() {
        let targets = update_targets(
            &catalog(&[("recap", "2.0.0")]), &Records::default(), &[],
            &Records::default(), &[],
            &installs(&["recap"]), &["recap".into()],
        );
        assert!(targets.codex.is_empty() && targets.claude_code.is_empty());
        assert_eq!(targets.workbuddy, ["recap"]);
        assert_eq!(targets.into_plan()["recap"], ["workbuddy"]);
    }

    #[test]
    fn gate_allows_keeps_codex_and_export_strict_but_not_claude_code() {
        let mut clients = clients::Clients {
            codex_cli: false, codex_desktop: false, claude_desktop: false, claude_code: false,
            workbuddy: false,
        };
        assert!(gate_allows("install-claude-code", &clients));
        assert!(gate_allows("install-workbuddy", &clients));
        for action in ["install", "export", "unknown"] {
            assert!(!gate_allows(action, &clients));
        }
        clients.codex_cli = true;
        assert!(gate_allows("install", &clients));
        assert!(!gate_allows("export", &clients));
        clients.codex_cli = false;
        clients.codex_desktop = true;
        assert!(gate_allows("install", &clients));
        clients.claude_desktop = true;
        assert!(gate_allows("export", &clients));
    }

    #[test]
    fn reports_and_registration_serialize_command_fields() {
        let report = UpdateReport {
            updated: vec!["recap".into()],
            failed: vec![UpdateFailure { id: "notes".into(), message: "download failed".into() }],
        };
        assert_eq!(serde_json::to_value(&report).unwrap(), serde_json::json!({
            "updated": ["recap"], "failed": [{"id": "notes", "message": "download failed"}]
        }));
        let reset = ResetReport { backups: vec!["backup".into()] };
        assert_eq!(serde_json::to_value(&reset).unwrap(), serde_json::json!({"backups": ["backup"]}));
        let records = Records::default();
        let reg = registration(
            "recap", &records, &[], &records, &[],
            &Records::default(), &[], false, false, false,
        );
        let value = serde_json::to_value(&reg).unwrap();
        for key in [
            "codexUpdate", "claudeCodeUpdate", "workbuddyUpdate",
            "codexResettable", "claudeCodeResettable", "workbuddyResettable",
        ] {
            assert_eq!(value.get(key).and_then(Value::as_bool), Some(false));
        }
    }

    #[test]
    fn reset_kinds_selects_changed_copies_for_each_agent() {
        for agent in ["codex", "claude-code", "workbuddy"] {
            assert_eq!(reset_kinds(agent, true, false), [agent]);
            assert_eq!(reset_kinds(agent, false, true), ["shared"]);
            assert_eq!(reset_kinds(agent, true, true), [agent, "shared"]);
            assert!(reset_kinds(agent, false, false).is_empty());
        }
    }
}
