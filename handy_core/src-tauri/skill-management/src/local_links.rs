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
    /// User-owned Skills. A matching directory here takes precedence over the
    /// official copy in `shared`, so forking a Skill leaves exactly one install.
    pub custom: PathBuf,
    pub state: PathBuf,
    pub targets: BTreeMap<String, PathBuf>,
}

type LinkFn<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

fn create_dir_link_with(
    primary: LinkFn<'_>,
    fallback: Option<LinkFn<'_>>,
    target: &Path,
    link: &Path,
) -> Result<(), String> {
    let Err(first) = primary(target, link) else {
        return Ok(());
    };
    let Some(fallback) = fallback else {
        return Err(format!("could not create skill link: {first}"));
    };
    fallback(target, link).map_err(|second| {
        if fs::symlink_metadata(link).is_ok() {
            let _ = fs::remove_dir(link);
        }
        format!("could not create skill link: {first}; junction fallback also failed: {second}. Turn on Developer Mode (Windows Settings > System > For developers) or run Kiword Listen as administrator, then try again.")
    })
}

#[cfg(windows)]
fn same_path(a: &Path, b: &Path) -> bool {
    fn normalized(path: &Path) -> Vec<u8> {
        let bytes = path.as_os_str().as_encoded_bytes();
        let mut result: Vec<_> = bytes
            .strip_prefix(br"\\?\")
            .unwrap_or(bytes)
            .iter()
            .map(|&byte| if byte == b'/' { b'\\' } else { byte })
            .collect();
        while result.last() == Some(&b'\\') {
            result.pop();
        }
        result
    }
    normalized(a).eq_ignore_ascii_case(&normalized(b))
}

#[cfg(not(windows))]
fn same_path(a: &Path, b: &Path) -> bool {
    a == b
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

    /// True when a user-owned copy shadows the official one for this id.
    pub fn user_owned(&self, id: &str) -> bool {
        let custom = self.custom.join(id);
        fs::symlink_metadata(&custom)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    }

    /// Resolves the directory a client should link to: the user-owned copy when
    /// it exists, otherwise the official shared copy.
    pub fn effective(&self, id: &str) -> PathBuf {
        if self.user_owned(id) {
            self.custom.join(id)
        } else {
            self.shared.join(id)
        }
    }

    fn paths(&self, id: &str, client: &str) -> Result<(PathBuf, PathBuf), String> {
        if !identifier(id) {
            return Err("invalid skill identifier".into());
        }
        let root = self.targets.get(client).ok_or("unknown skill client")?;
        Ok((root.join(id), self.effective(id)))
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
        same_path(&actual, target)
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
        #[cfg(windows)]
        let primary: LinkFn<'_> = &|target, link| std::os::windows::fs::symlink_dir(target, link);
        #[cfg(unix)]
        let primary: LinkFn<'_> = &|target, link| std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let fallback: Option<LinkFn<'_>> = Some(&|target, link| junction::create(target, link));
        #[cfg(not(windows))]
        let fallback = None;
        self.register_with(id, client, primary, fallback)
    }

    fn register_with(
        &self,
        id: &str,
        client: &str,
        primary: LinkFn<'_>,
        fallback: Option<LinkFn<'_>>,
    ) -> Result<(), String> {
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
        create_dir_link_with(primary, fallback, &target, &link)?;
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
        let (link, _) = self.paths(id, client)?;
        let mut records = self.records()?;
        if records.links.get(id).and_then(|r| r.get(client)) != Some(&link) {
            return Err("unmanaged skill link".into());
        }
        match fs::symlink_metadata(&link) {
            Ok(_) => {
                // The link may point at either the official or the user-owned
                // copy; both belong to this Skill, so either is safe to remove.
                if !Self::matches(&link, &self.shared.join(id))
                    && !Self::matches(&link, &self.custom.join(id))
                {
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

    fn link_fixture(root: &Path) -> LocalLinks {
        let shared = root.join("shared");
        fs::create_dir_all(shared.join("sample")).unwrap();
        fs::write(shared.join("sample/SKILL.md"), "shared content").unwrap();
        LocalLinks {
            shared,
            custom: root.join("custom"),
            state: root.join("state/links.json"),
            targets: BTreeMap::from([("codex".into(), root.join("codex"))]),
        }
    }

    #[test]
    fn fallback_link_is_used_when_the_primary_fails() {
        let temp = tempfile::tempdir().unwrap();
        let links = link_fixture(temp.path());
        #[cfg(windows)]
        let fallback = |target: &Path, link: &Path| junction::create(target, link);
        #[cfg(unix)]
        let fallback = |target: &Path, link: &Path| std::os::unix::fs::symlink(target, link);
        links
            .register_with(
                "sample",
                "codex",
                &|_, _| Err(io::Error::other("denied")),
                Some(&fallback),
            )
            .unwrap();
        assert!(links.intact("sample", "codex"));
        assert_eq!(
            fs::read(temp.path().join("codex/sample/SKILL.md")).unwrap(),
            b"shared content"
        );
    }

    #[test]
    fn both_link_attempts_failing_leaves_nothing_behind() {
        let temp = tempfile::tempdir().unwrap();
        let links = link_fixture(temp.path());
        let error = links
            .register_with(
                "sample",
                "codex",
                &|_, _| Err(io::Error::other("primary denied")),
                Some(&|_, _| Err(io::Error::other("fallback denied"))),
            )
            .unwrap_err();
        assert!(error.contains("primary denied") && error.contains("fallback denied"));
        assert!(error.contains("Developer Mode"));
        assert_eq!(
            fs::symlink_metadata(temp.path().join("codex/sample"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(!links.records().unwrap().links.contains_key("sample"));
        assert_eq!(
            fs::read(links.shared.join("sample/SKILL.md")).unwrap(),
            b"shared content"
        );
    }

    #[test]
    fn a_failed_fallback_does_not_leave_an_empty_directory() {
        let temp = tempfile::tempdir().unwrap();
        let links = link_fixture(temp.path());
        let fallback = |_: &Path, link: &Path| {
            fs::create_dir(link)?;
            Err(io::Error::other("incomplete fallback"))
        };
        let error = links
            .register_with(
                "sample",
                "codex",
                &|_, _| Err(io::Error::other("denied")),
                Some(&fallback),
            )
            .unwrap_err();
        assert!(error.contains("incomplete fallback"));
        assert_eq!(
            fs::symlink_metadata(temp.path().join("codex/sample"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(windows)]
    #[test]
    fn same_path_ignores_verbatim_prefix_and_case_on_windows() {
        let plain = Path::new(r"C:\Users\x\Skills\a");
        assert!(same_path(plain, Path::new(r"\\?\c:\users\x\skills\a\")));
        assert!(same_path(plain, Path::new("c:/Users/x/Skills/a/")));
        assert!(!same_path(plain, Path::new(r"C:\Users\x\Skills\b")));
    }

    #[cfg(not(windows))]
    #[test]
    fn same_path_compares_paths_exactly() {
        assert!(same_path(Path::new("skills/a"), Path::new("skills/a")));
        assert!(!same_path(Path::new("skills/a"), Path::new("Skills/a")));
    }

    #[cfg(windows)]
    #[test]
    fn junction_is_verified_and_removed_only_while_it_points_to_the_shared_skill() {
        let temp = tempfile::tempdir().unwrap();
        let links = link_fixture(temp.path());
        let register = || {
            links.register_with(
                "sample",
                "codex",
                &|_, _| Err(io::Error::from_raw_os_error(1314)),
                Some(&|target, link| junction::create(target, link)),
            )
        };
        let (link, target) = links.paths("sample", "codex").unwrap();
        register().unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(links.intact("sample", "codex"));
        assert_eq!(
            fs::read(link.join("SKILL.md")).unwrap(),
            fs::read(target.join("SKILL.md")).unwrap()
        );
        links.unregister("sample", "codex").unwrap();
        assert_eq!(
            fs::symlink_metadata(&link).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            fs::read(target.join("SKILL.md")).unwrap(),
            b"shared content"
        );

        register().unwrap();
        fs::remove_dir(&link).unwrap();
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        junction::create(&other, &link).unwrap();
        assert!(!links.intact("sample", "codex"));
        assert!(links.unregister("sample", "codex").is_err());
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn links_are_per_client_and_removal_preserves_shared_skill() {
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("shared");
        fs::create_dir_all(shared.join("sample")).unwrap();
        fs::write(shared.join("sample/SKILL.md"), "test").unwrap();
        let links = LocalLinks {
            shared: shared.clone(),
            custom: temp.path().join("custom"),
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
    fn a_user_owned_copy_replaces_the_installed_official_skill() {
        let temp = tempfile::tempdir().unwrap();
        let links = link_fixture(temp.path());
        links.register("sample", "codex").unwrap();
        assert_eq!(
            fs::read_to_string(temp.path().join("codex/sample/SKILL.md")).unwrap(),
            "shared content"
        );

        // Fork: drop the official link, then write the user-owned copy and
        // reconnect, so the client is linked to a single copy.
        links.unregister("sample", "codex").unwrap();
        fs::create_dir_all(links.custom.join("sample")).unwrap();
        fs::write(links.custom.join("sample/SKILL.md"), "my version").unwrap();
        links.register("sample", "codex").unwrap();
        assert!(links.intact("sample", "codex"));
        assert_eq!(
            fs::read_to_string(temp.path().join("codex/sample/SKILL.md")).unwrap(),
            "my version"
        );

        // Restore: drop the user-owned copy and reconnect to the official one.
        links.unregister("sample", "codex").unwrap();
        fs::remove_dir_all(links.custom.join("sample")).unwrap();
        links.register("sample", "codex").unwrap();
        assert!(links.intact("sample", "codex"));
        assert_eq!(
            fs::read_to_string(temp.path().join("codex/sample/SKILL.md")).unwrap(),
            "shared content"
        );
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
            custom: temp.path().join("custom"),
            state: temp.path().join("state/links.json"),
            targets: BTreeMap::from([("codex".into(), target.clone())]),
        };
        assert!(links.register("sample", "codex").is_err());
        assert!(links.unregister("sample", "codex").is_err());
        assert!(target.join("sample/keep").exists());
    }
}
