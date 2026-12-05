//! Owned per-client links to Skills stored under application data.
use crate::{identifier, release::save};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default, Serialize, Deserialize)]
struct Registrations {
    links: BTreeMap<String, BTreeMap<String, PathBuf>>,
}

pub struct LocalLinks {
    pub shared: PathBuf,
    pub state: PathBuf,
    pub targets: BTreeMap<String, PathBuf>,
}

impl LocalLinks {
    pub fn ids(&self, client: &str) -> Result<Vec<String>, String> {
        if !self.targets.contains_key(client) {
            return Err("unknown skill client".into());
        }
        Ok(self
            .records()?
            .links
            .into_iter()
            .filter_map(|(id, clients)| clients.contains_key(client).then_some(id))
            .collect())
    }
    fn records(&self) -> Result<Registrations, String> {
        match fs::read(&self.state) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Registrations::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn paths(&self, id: &str, client: &str) -> Result<(PathBuf, PathBuf), String> {
        if !identifier(id) {
            return Err("invalid skill identifier".into());
        }
        let root = self.targets.get(client).ok_or("unknown skill client")?;
        Ok((root.join(id), self.shared.join(id)))
    }

    fn matches(link: &Path, target: &Path) -> bool {
        let Ok(metadata) = fs::symlink_metadata(link) else {
            return false;
        };
        if !metadata.file_type().is_symlink() {
            return false;
        }
        let Ok(actual) = fs::read_link(link) else {
            return false;
        };
        actual == target
    }

    pub fn intact(&self, id: &str, client: &str) -> bool {
        let Ok((link, target)) = self.paths(id, client) else {
            return false;
        };
        self.records()
            .ok()
            .and_then(|r| r.links.get(id)?.get(client).cloned())
            .is_some_and(|owned| owned == link && Self::matches(&link, &target))
    }

    pub fn register(&self, id: &str, client: &str) -> Result<(), String> {
        let (link, target) = self.paths(id, client)?;
        if !target.is_absolute() || !target.is_dir() {
            return Err("shared skill unavailable".into());
        }
        let mut records = self.records()?;
        let owned = records.links.get(id).and_then(|r| r.get(client));
        if fs::symlink_metadata(&link).is_ok() {
            return if owned == Some(&link) && Self::matches(&link, &target) {
                Ok(())
            } else {
                Err("client skill path already exists; review it before installing".into())
            };
        }
        let parent = link.parent().ok_or("invalid client directory")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let parent_meta = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
        if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
            return Err("client skill directory is not a regular directory".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if parent_meta.file_attributes() & 1024 != 0 {
                return Err("client skill directory is not a regular directory".into());
            }
        }
        #[cfg(windows)]
        let result = std::os::windows::fs::symlink_dir(&target, &link);
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(&target, &link);
        result.map_err(|e| format!("could not create skill link: {e}"))?;
        records
            .links
            .entry(id.into())
            .or_default()
            .insert(client.into(), link.clone());
        if let Err(error) = save(&self.state, &records) {
            if Self::matches(&link, &target) {
                #[cfg(windows)]
                let _ = fs::remove_dir(&link);
                #[cfg(unix)]
                let _ = fs::remove_file(&link);
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn unregister(&self, id: &str, client: &str) -> Result<(), String> {
        let (link, target) = self.paths(id, client)?;
        let mut records = self.records()?;
        if records.links.get(id).and_then(|r| r.get(client)) != Some(&link) {
            return Err("unmanaged skill link".into());
        }
        match fs::symlink_metadata(&link) {
            Ok(_) => {
                if !Self::matches(&link, &target) {
                    return Err("skill link changed; review it before removing".into());
                }
                #[cfg(windows)]
                fs::remove_dir(&link).map_err(|e| e.to_string())?;
                #[cfg(unix)]
                fs::remove_file(&link).map_err(|e| e.to_string())?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
        if let Some(clients) = records.links.get_mut(id) {
            clients.remove(client);
            if clients.is_empty() {
                records.links.remove(id);
            }
        }
        save(&self.state, &records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn links_are_per_client_and_removal_preserves_shared_skill() {
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("shared");
        fs::create_dir_all(shared.join("sample")).unwrap();
        fs::write(shared.join("sample/SKILL.md"), "test").unwrap();
        let links = LocalLinks {
            shared: shared.clone(),
            state: temp.path().join("state/links.json"),
            targets: BTreeMap::from([
                ("codex".into(), temp.path().join("codex")),
                ("claude-code".into(), temp.path().join("claude")),
            ]),
        };
        links.register("sample", "codex").unwrap();
        links.register("sample", "claude-code").unwrap();
        assert!(links.intact("sample", "codex"));
        assert!(links.intact("sample", "claude-code"));
        fs::write(shared.join("sample/SKILL.md"), "updated").unwrap();
        assert_eq!(
            fs::read_to_string(temp.path().join("claude/sample/SKILL.md")).unwrap(),
            "updated"
        );
        links.unregister("sample", "codex").unwrap();
        assert!(links.intact("sample", "claude-code"));
        assert!(shared.join("sample/SKILL.md").exists());
        assert!(!links.intact("sample", "codex"));
    }

    #[test]
    fn refuses_foreign_paths() {
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("shared");
        fs::create_dir_all(shared.join("sample")).unwrap();
        let target = temp.path().join("codex");
        fs::create_dir_all(target.join("sample")).unwrap();
        fs::write(target.join("sample/keep"), "personal").unwrap();
        let links = LocalLinks {
            shared,
            state: temp.path().join("state/links.json"),
            targets: BTreeMap::from([("codex".into(), target.clone())]),
        };
        assert!(links.register("sample", "codex").is_err());
        assert!(links.unregister("sample", "codex").is_err());
        assert!(target.join("sample/keep").exists());
    }
}
