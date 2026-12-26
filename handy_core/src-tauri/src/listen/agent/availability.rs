//! CLI availability detection for the agent catalog (design D7).
//!
//! An entry is available when its CLI resolves on PATH and, if the catalog
//! declares minimum versions, `<cli> --version` reports a supported release.
//! Results are cached per process and can be refreshed from the command layer.
//! Unavailable entries are kept in the returned list with a reason code so the
//! picker can disable them and show the catalog's install/login guidance.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta::Type;

use super::catalog::{self, AgentCatalogEntry};
use crate::listen::claude_connect::resolve_cli;

/// Bound on one `<cli> --version` probe. Version output is local and fast;
/// a CLI that hangs is treated as not checkable instead of blocking the picker.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// Poll interval while waiting for the version probe to exit.
const PROBE_POLL: Duration = Duration::from_millis(25);

/// Spawns helper processes without flashing a console window.
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Why an agent cannot be used on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum UnavailableReason {
    /// The CLI was not found on PATH.
    NotInstalled,
    /// The CLI exists but reports a version below the catalog floor.
    VersionTooOld,
    /// The CLI exists but `--version` failed or reported no parseable version.
    VersionUnreadable,
}

/// Availability snapshot for one catalog entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentAvailability {
    pub available: bool,
    /// Version reported by the CLI when a version gate ran.
    pub installed_version: Option<String>,
    /// First-release floor the installed version failed, when too old.
    pub minimum_version: Option<String>,
    /// Why the agent is unavailable; `None` when available.
    pub reason: Option<UnavailableReason>,
}

/// Catalog entry paired with its availability, returned to the picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentCatalogItem {
    pub entry: AgentCatalogEntry,
    pub availability: AgentAvailability,
}

/// Per-process availability cache; `refresh` re-runs detection.
pub struct CatalogCache {
    items: Mutex<Option<Vec<AgentCatalogItem>>>,
}

impl CatalogCache {
    pub const fn new() -> Self {
        Self {
            items: Mutex::new(None),
        }
    }

    /// Returns the cached snapshot, running `detect` on first use.
    pub fn list(&self, detect: impl FnOnce() -> Vec<AgentCatalogItem>) -> Vec<AgentCatalogItem> {
        if let Some(items) = self
            .items
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned())
        {
            return items;
        }
        self.refresh(detect)
    }

    /// Re-runs detection and replaces the cached snapshot.
    pub fn refresh(
        &self,
        detect: impl FnOnce() -> Vec<AgentCatalogItem>,
    ) -> Vec<AgentCatalogItem> {
        let items = detect();
        if let Ok(mut guard) = self.items.lock() {
            *guard = Some(items.clone());
        }
        items
    }
}

impl Default for CatalogCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Cached catalog snapshot; runs CLI detection on first access.
pub fn list_catalog() -> Vec<AgentCatalogItem> {
    cache().list(detect_all)
}

/// Re-runs CLI detection and updates the cached snapshot.
pub fn refresh_catalog() -> Vec<AgentCatalogItem> {
    cache().refresh(detect_all)
}

fn cache() -> &'static CatalogCache {
    static CACHE: OnceLock<CatalogCache> = OnceLock::new();
    CACHE.get_or_init(CatalogCache::new)
}

/// Detects availability for every catalog entry in display order.
pub fn detect_all() -> Vec<AgentCatalogItem> {
    catalog::catalog()
        .into_iter()
        .map(|entry| {
            let availability = detect(&entry);
            AgentCatalogItem {
                entry,
                availability,
            }
        })
        .collect()
}

/// Detects availability for one entry using the real PATH resolver and CLI.
pub fn detect(entry: &AgentCatalogEntry) -> AgentAvailability {
    evaluate(entry, |command| resolve_cli(command), probe_version)
}

/// Availability rule with injectable resolver and version probe for tests.
fn evaluate<Resolve, VersionOf>(
    entry: &AgentCatalogEntry,
    resolve: Resolve,
    version_of: VersionOf,
) -> AgentAvailability
where
    Resolve: Fn(&str) -> Option<PathBuf>,
    VersionOf: Fn(&Path) -> Option<String>,
{
    let Some(cli) = resolve(&entry.launch.command) else {
        return AgentAvailability {
            available: false,
            installed_version: None,
            minimum_version: None,
            reason: Some(UnavailableReason::NotInstalled),
        };
    };

    // Without a declared floor there is nothing to compare, so skip the probe.
    if entry.minimum_versions.is_empty() {
        return AgentAvailability {
            available: true,
            installed_version: None,
            minimum_version: None,
            reason: None,
        };
    }

    let Some(version) = version_of(&cli) else {
        return AgentAvailability {
            available: false,
            installed_version: None,
            minimum_version: None,
            reason: Some(UnavailableReason::VersionUnreadable),
        };
    };

    match minimum_floor_for(&version, &entry.minimum_versions) {
        Some(floor) if !version_at_least(&version, floor) => AgentAvailability {
            available: false,
            installed_version: Some(version),
            minimum_version: Some(floor.to_string()),
            reason: Some(UnavailableReason::VersionTooOld),
        },
        _ => AgentAvailability {
            available: true,
            installed_version: Some(version),
            minimum_version: None,
            reason: None,
        },
    }
}

/// Runs `<cli> --version` with a short timeout and parses the reported version.
fn probe_version(cli: &Path) -> Option<String> {
    let mut command = std::process::Command::new(cli);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + VERSION_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(PROBE_POLL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }

    let output = child.wait_with_output().ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_version(&text)
}

/// Extracts the first dotted numeric version (`1.18.31`, optionally
/// `v`-prefixed or followed by a prerelease suffix) from CLI output.
pub fn parse_version(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        // Skip digits glued to a word, such as `node20.1`, but keep a leading
        // `v` as in `v1.2.3`.
        let glued_to_word = index > 0
            && bytes[index - 1].is_ascii_alphabetic()
            && !(matches!(bytes[index - 1], b'v' | b'V')
                && (index == 1 || !bytes[index - 2].is_ascii_alphanumeric()));
        let start = index;
        while index < bytes.len() && (bytes[index].is_ascii_digit() || bytes[index] == b'.') {
            index += 1;
        }
        if glued_to_word {
            continue;
        }
        let candidate = output[start..index].trim_end_matches('.');
        let parts: Vec<&str> = candidate.split('.').collect();
        if parts.len() >= 2 && parts.iter().all(|part| !part.is_empty()) {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Selects the release floor that applies to `version`: the last floor whose
/// major is not above the version's major, or the first floor for older
/// majors (mirrors Orca's `agentCliMinimumVersion`, MIT).
pub fn minimum_floor_for<'a>(version: &str, floors: &'a [String]) -> Option<&'a str> {
    let (major, _, _) = version_tuple(version)?;
    let mut chosen = None;
    for floor in floors {
        if let Some((floor_major, _, _)) = version_tuple(floor) {
            if floor_major <= major {
                chosen = Some(floor.as_str());
            }
        }
    }
    chosen.or_else(|| floors.first().map(String::as_str))
}

/// Whether `version` is at least `minimum`.
pub fn version_at_least(version: &str, minimum: &str) -> bool {
    match (version_tuple(version), version_tuple(minimum)) {
        (Some(version), Some(minimum)) => version >= minimum,
        _ => false,
    }
}

fn version_tuple(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.').take(3);
    let major = leading_number(parts.next()?)?;
    let minor = parts.next().and_then(leading_number).unwrap_or(0);
    let patch = parts.next().and_then(leading_number).unwrap_or(0);
    Some((major, minor, patch))
}

fn leading_number(part: &str) -> Option<u64> {
    let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn entry(id: &str) -> AgentCatalogEntry {
        catalog::find(id).unwrap_or_else(|| panic!("missing catalog entry {id}"))
    }

    #[test]
    fn parses_versions_from_cli_output() {
        assert_eq!(
            parse_version("2.1.267 (Claude Code)").as_deref(),
            Some("2.1.267")
        );
        assert_eq!(parse_version("codex-cli 0.175.0\n").as_deref(), Some("0.175.0"));
        assert_eq!(parse_version("v1.2.3").as_deref(), Some("1.2.3"));
        assert_eq!(
            parse_version("gemini 0.68.0-alpha.1").as_deref(),
            Some("0.68.0")
        );
        assert_eq!(parse_version("no version here"), None);
        assert_eq!(parse_version("node20.1 build"), None);
        assert_eq!(parse_version("1."), None);
    }

    #[test]
    fn compares_versions_and_selects_release_floors() {
        assert!(version_at_least("0.68.0", "0.68.0"));
        assert!(!version_at_least("0.67.9", "0.68.0"));
        assert!(version_at_least("0.175.0", "0.68.0"));
        assert!(!version_at_least("garbage", "0.68.0"));

        let floors: Vec<String> = vec!["1.18.31".to_string(), "2.0.14".to_string()];
        assert_eq!(minimum_floor_for("1.18.31", &floors), Some("1.18.31"));
        assert_eq!(minimum_floor_for("1.19.0", &floors), Some("1.18.31"));
        assert_eq!(minimum_floor_for("2.0.14", &floors), Some("2.0.14"));
        // 2.0.0 is on the 2.x line and below its floor.
        assert_eq!(minimum_floor_for("2.0.0", &floors), Some("2.0.14"));
        // An older major falls back to the first floor.
        assert_eq!(minimum_floor_for("0.9.0", &floors), Some("1.18.31"));
    }

    #[test]
    fn missing_binary_maps_to_not_installed() {
        let gemini = entry("gemini");
        let availability = evaluate(&gemini, |_| None, |_| panic!("probe must not run"));
        assert!(!availability.available);
        assert_eq!(availability.reason, Some(UnavailableReason::NotInstalled));
        assert!(!gemini.install_guidance.is_empty());
    }

    #[test]
    fn low_version_maps_to_version_too_old() {
        let gemini = entry("gemini");
        let availability = evaluate(
            &gemini,
            |_| Some(PathBuf::from("gemini")),
            |_| Some("0.67.0".to_string()),
        );
        assert!(!availability.available);
        assert_eq!(availability.reason, Some(UnavailableReason::VersionTooOld));
        assert_eq!(availability.installed_version.as_deref(), Some("0.67.0"));
        assert_eq!(availability.minimum_version.as_deref(), Some("0.68.0"));
    }

    #[test]
    fn supported_version_is_available() {
        let opencode = entry("opencode");
        let availability = evaluate(
            &opencode,
            |_| Some(PathBuf::from("opencode")),
            |_| Some("2.0.14".to_string()),
        );
        assert!(availability.available);
        assert_eq!(availability.reason, None);
        assert_eq!(availability.installed_version.as_deref(), Some("2.0.14"));
        assert_eq!(availability.minimum_version, None);

        let unreadable = evaluate(
            &opencode,
            |_| Some(PathBuf::from("opencode")),
            |_| None,
        );
        assert!(!unreadable.available);
        assert_eq!(
            unreadable.reason,
            Some(UnavailableReason::VersionUnreadable)
        );
    }

    #[test]
    fn entry_without_floor_skips_version_probe() {
        let claude = entry("claude");
        assert!(claude.minimum_versions.is_empty());
        let availability = evaluate(
            &claude,
            |_| Some(PathBuf::from("claude")),
            |_| panic!("version probe must be skipped"),
        );
        assert!(availability.available);
        assert_eq!(availability.installed_version, None);
    }

    #[test]
    fn cache_reuses_snapshot_until_refreshed() {
        let cache = CatalogCache::new();
        let calls = Cell::new(0);
        let detect = || {
            calls.set(calls.get() + 1);
            Vec::new()
        };

        let _ = cache.list(detect);
        let _ = cache.list(detect);
        assert_eq!(calls.get(), 1);

        let _ = cache.refresh(detect);
        assert_eq!(calls.get(), 2);
        let _ = cache.list(detect);
        assert_eq!(calls.get(), 2);
    }
}
