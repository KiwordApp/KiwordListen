use crate::{
    identifier,
    package::{digest, Package},
    records::{Record, Records},
    release::save,
    Skill,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn present(p: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(p) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(err(e)),
    }
}
fn ordinary(p: &Path) -> Result<fs::Metadata, String> {
    let m = fs::symlink_metadata(p).map_err(err)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 1024 != 0 {
            return Err("unexpected reparse point".into());
        }
    }
    if m.file_type().is_symlink() {
        return Err("unexpected symbolic link".into());
    }
    Ok(m)
}
fn ignored_junk(name: &str, is_dir: bool) -> bool {
    if is_dir {
        return name.eq_ignore_ascii_case("__pycache__");
    }
    name.eq_ignore_ascii_case(".DS_Store")
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name.starts_with("._")
}
fn matches(root: &Path, record: &Record) -> Result<bool, String> {
    fn visit(
        root: &Path,
        dir: &Path,
        expected: &BTreeMap<String, String>,
        seen: &mut usize,
    ) -> Result<bool, String> {
        if !ordinary(dir)?.is_dir() {
            return Ok(false);
        }
        for e in fs::read_dir(dir).map_err(err)? {
            let path = e.map_err(err)?.path();
            let key = path
                .strip_prefix(root)
                .map_err(err)?
                .to_str()
                .ok_or("invalid path")?
                .replace('\\', "/");
            let meta = ordinary(&path)?;
            let name = path.file_name().and_then(|n| n.to_str()).ok_or("invalid path")?;
            let has_expected_children = || {
                let prefix = format!("{key}/");
                expected.keys().any(|k| k.starts_with(&prefix))
            };
            if (meta.is_file() || meta.is_dir()) && ignored_junk(name, meta.is_dir())
                && !expected.contains_key(&key) && !has_expected_children()
            {
                continue;
            }
            if meta.is_dir() {
                if !has_expected_children() || !visit(root, &path, expected, seen)? {
                    return Ok(false);
                }
            } else {
                let Some(hash) = expected.get(&key) else {
                    return Ok(false);
                };
                if !meta.is_file() || meta.len() > 8 * 1024 * 1024 {
                    return Ok(false);
                }
                let mut bytes = Vec::new();
                fs::File::open(path)
                    .map_err(err)?
                    .take(8 * 1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(err)?;
                if digest(&bytes) != *hash {
                    return Ok(false);
                }
                *seen += 1;
            }
        }
        Ok(true)
    }
    let mut seen = 0;
    Ok(
        present(root)?
            && visit(root, root, &record.files, &mut seen)?
            && seen == record.files.len(),
    )
}

#[derive(Serialize, Deserialize)]
struct Journal {
    id: String,
    work: String,
    old: Option<Record>,
    new: Option<Record>,
}
#[derive(Serialize, Deserialize)]
struct MigrationJournal {
    id: String,
    client: String,
    previous: Record,
}
pub struct Managed {
    pub root: PathBuf,
    pub data: PathBuf,
}
impl Managed {
    pub fn recover_migration(&self, links: &crate::local_links::LocalLinks) -> Result<(), String> {
        let journal_path = self.data.join("migration.json");
        if !present(&journal_path)? { return Ok(()); }
        let journal: MigrationJournal = serde_json::from_slice(&fs::read(&journal_path).map_err(err)?).map_err(err)?;
        if !identifier(&journal.id) || journal.previous.skill.id != journal.id {
            return Err("invalid migration journal".into());
        }
        let target = self.root.join(&journal.id);
        let backup = self.root.join(format!(".kiword-migration-{}", journal.id));
        let committed = !self.records()?.codex.contains_key(&journal.id);
        if present(&backup)? {
            if !matches(&backup, &journal.previous)? { return Err("migration backup changed".into()); }
            if committed {
                if !links.intact(&journal.id, &journal.client) { return Err("migration link changed".into()); }
                fs::remove_dir_all(&backup).map_err(err)?;
            } else {
                if present(&target)? {
                    if !links.intact(&journal.id, &journal.client) { return Err("migration target changed".into()); }
                    links.unregister(&journal.id, &journal.client)?;
                }
                fs::rename(&backup, &target).map_err(err)?;
            }
        } else if !committed && !matches(&target, &journal.previous)? {
            return Err("migration source changed".into());
        }
        fs::remove_file(journal_path).map_err(err)
    }

    pub fn migrate(&self, id: &str, client: &str, links: &crate::local_links::LocalLinks) -> Result<(), String> {
        self.recover()?;
        self.recover_migration(links)?;
        if !identifier(id) { return Err("invalid skill identifier".into()); }
        let mut records = self.records()?;
        let previous = records.codex.get(id).cloned().ok_or("unmanaged skill")?;
        if !self.intact(&previous) { return Err("managed files changed".into()); }
        let backup = self.root.join(format!(".kiword-migration-{id}"));
        if present(&backup)? { return Err("migration backup already exists".into()); }
        save(&self.data.join("migration.json"), &MigrationJournal { id: id.into(), client: client.into(), previous })?;
        let result = (|| {
            fs::rename(self.root.join(id), &backup).map_err(err)?;
            links.register(id, client)?;
            records.codex.remove(id);
            save(&self.data.join("records.json"), &records)
        })();
        self.recover_migration(links)?;
        result
    }
    pub fn records(&self) -> Result<Records, String> {
        let path = self.data.join("records.json");
        if !present(&path)? {
            return Ok(Records::default());
        }
        serde_json::from_slice(&fs::read(path).map_err(err)?).map_err(err)
    }
    pub fn export(&self, skill: &Skill, package: &Package) -> Result<Record, String> {
        let folder = self.data.join("exports");
        fs::create_dir_all(&folder).map_err(err)?;
        let mut file = tempfile::Builder::new()
            .prefix(&format!("{}-{}-", skill.id, skill.version))
            .suffix(".zip")
            .tempfile_in(folder)
            .map_err(err)?;
        use std::io::Write;
        file.write_all(&package.zip)
            .and_then(|_| file.as_file().sync_all())
            .map_err(err)?;
        let location = file.path().to_owned();
        let record = Record {
            skill: skill.clone(),
            location,
            files: BTreeMap::new(),
        };
        let mut records = self.records()?;
        records
            .claude_exports
            .insert(skill.id.clone(), record.clone());
        let (_, location) = file.keep().map_err(err)?;
        if let Err(e) = save(&self.data.join("records.json"), &records) {
            fs::remove_file(location).map_err(err)?;
            return Err(e);
        }
        Ok(record)
    }
    /// Removes a Claude Desktop export: delete the exported zip and drop the
    /// record. A zip already deleted externally still clears the stale record
    /// and reports success (spec's stale-record scenario).
    pub fn remove_export(&self, id: &str) -> Result<(), String> {
        let mut records = self.records()?;
        let record = records
            .claude_exports
            .remove(id)
            .ok_or("unmanaged export")?;
        match fs::remove_file(&record.location) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(err(e)),
        }
        save(&self.data.join("records.json"), &records)
    }
    pub fn intact(&self, record: &Record) -> bool {
        identifier(&record.skill.id)
            && matches(&self.root.join(&record.skill.id), record).unwrap_or(false)
    }
    /// Moves a modified managed skill to backups and clears its record.
    /// Returns the backup path, or `None` if the skill was already removed.
    pub fn quarantine(&self, id: &str, backups: &Path, kind: &str) -> Result<Option<PathBuf>, String> {
        if !identifier(id) {
            return Err("invalid skill identifier".into());
        }
        if !matches!(kind, "shared" | "codex" | "claude-code") {
            return Err("invalid backup kind".into());
        }
        self.recover()?;
        if !ordinary(&self.root)?.is_dir() {
            return Err("managed root is not a directory".into());
        }
        let mut records = self.records()?;
        let record = records.codex.get(id).ok_or("unmanaged skill")?;
        let target = self.root.join(id);
        let moved = if present(&target)? {
            ordinary(&target)?;
            if matches(&target, record)? {
                return Err("nothing to reset".into());
            }
            let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_err(err)?.as_secs();
            fs::create_dir_all(backups).map_err(err)?;
            let name = format!("{id}-{seconds}-{kind}");
            let mut dest = backups.join(&name);
            let mut suffix = 0u64;
            while present(&dest)? {
                suffix += 1;
                dest = backups.join(format!("{name}-{suffix}"));
            }
            fs::rename(&target, &dest).map_err(err)?;
            Some(dest)
        } else {
            None
        };
        records.codex.remove(id);
        if let Err(error) = save(&self.data.join("records.json"), &records) {
            if let Some(dest) = &moved {
                if let Err(rollback) = fs::rename(dest, &target) {
                    return Err(format!("{error}; could not restore backup at {}: {rollback}", dest.display()));
                }
            }
            return Err(error);
        }
        Ok(moved)
    }
    // Callers serialize all transactions, including recovery, for this store.
    pub fn change(&self, skill: &Skill, package: Option<&Package>) -> Result<(), String> {
        if !identifier(&skill.id) {
            return Err("invalid skill identifier".into());
        }
        self.recover()?;
        fs::create_dir_all(&self.root).map_err(err)?;
        if let Some(parent) = self.root.parent() {
            ordinary(parent)?;
        }
        ordinary(&self.root)?;
        let target = self.root.join(&skill.id);
        let mut records = self.records()?;
        let old = records.codex.get(&skill.id).cloned();
        match &old {
            Some(r) if !matches(&target, r)? => return Err("managed files changed".into()),
            None if present(&target)? || package.is_none() => return Err("unmanaged target".into()),
            _ => {}
        }
        if let (Some(previous), Some(next)) = (&old, package) {
            if previous.skill.version == skill.version
                && previous.files.len() == next.files.len()
                && next
                    .files
                    .iter()
                    .all(|(key, value)| previous.files.get(key) == Some(&digest(value)))
            {
                return Ok(());
            }
        }
        let work = tempfile::Builder::new()
            .prefix(".kiword-")
            .tempdir_in(&self.root)
            .map_err(err)?;
        let stage = work.path().join("new");
        let new = if let Some(pkg) = package {
            fs::create_dir(&stage).map_err(err)?;
            let mut files = BTreeMap::new();
            for (key, bytes) in &pkg.files {
                let path = stage.join(key);
                fs::create_dir_all(path.parent().ok_or("invalid path")?).map_err(err)?;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .and_then(|mut f| {
                        use std::io::Write;
                        f.write_all(bytes)?;
                        f.sync_all()
                    })
                    .map_err(err)?;
                files.insert(key.clone(), digest(bytes));
            }
            Some(Record {
                skill: skill.clone(),
                location: target.clone(),
                files,
            })
        } else {
            None
        };
        let journal = Journal {
            id: skill.id.clone(),
            work: work
                .path()
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or("invalid staging name")?
                .into(),
            old,
            new,
        };
        save(&self.data.join("pending.json"), &journal)?;
        let work = work.keep();
        let result = (|| {
            if let Some(previous) = &journal.old {
                fs::rename(&target, work.join("old")).map_err(err)?;
                if !matches(&work.join("old"), previous)? {
                    return Err("managed files changed".to_string());
                }
            }
            if let Some(next) = &journal.new {
                fs::rename(stage, &target).map_err(err)?;
                records.codex.insert(skill.id.clone(), next.clone());
            } else {
                records.codex.remove(&skill.id);
            }
            save(&self.data.join("records.json"), &records)
        })();
        self.recover()?;
        result
    }
    pub fn recover(&self) -> Result<(), String> {
        let path = self.data.join("pending.json");
        if !present(&path)? {
            return Ok(());
        }
        let j: Journal = serde_json::from_slice(&fs::read(&path).map_err(err)?).map_err(err)?;
        if !identifier(&j.id)
            || !j
                .work
                .strip_prefix(".kiword-")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric()))
        {
            return Err("invalid transaction".into());
        }
        if let Some(parent) = self.root.parent() {
            ordinary(parent)?;
        }
        ordinary(&self.root)?;
        let work = self.root.join(&j.work);
        let target = self.root.join(&j.id);
        let old = work.join("old");
        let records = self.records()?;
        let committed = match (records.codex.get(&j.id), &j.new) {
            (Some(r), Some(n)) => r.skill.version == n.skill.version && r.files == n.files,
            (None, None) => true,
            _ => false,
        };
        if present(&work)? {
            ordinary(&work)?;
            if !committed {
                if present(&target)? && (present(&old)? || j.old.is_none()) {
                    if !j
                        .new
                        .as_ref()
                        .is_some_and(|r| matches(&target, r).unwrap_or(false))
                    {
                        return Err("transaction target changed".into());
                    }
                    fs::rename(&target, work.join("rollback")).map_err(err)?;
                }
                if present(&old)? {
                    fs::rename(&old, &target).map_err(err)?
                }
            } else if let Some(r) = &j.old {
                if present(&old)? && !matches(&old, r)? {
                    return Err("backup changed".into());
                }
            }
            // Only discard staged trees whose entire contents still match the journal.
            for entry in fs::read_dir(&work).map_err(err)? {
                let entry = entry.map_err(err)?;
                let expected = match entry.file_name().to_str() {
                    Some("old") => j.old.as_ref(),
                    Some("new" | "rollback") => j.new.as_ref(),
                    _ => None,
                };
                if !expected.is_some_and(|r| matches(&entry.path(), r).unwrap_or(false)) {
                    return Err("staging folder contains unexpected files".into());
                }
                fs::remove_dir_all(entry.path()).map_err(err)?;
            }
            fs::remove_dir(work).map_err(err)?;
        }
        fs::remove_file(path).map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Managed, Skill, Package) {
        let t = tempfile::tempdir().unwrap();
        let m = Managed {
            root: t.path().join("skills"),
            data: t.path().join("data"),
        };
        let skill = crate::Catalog::parse(crate::tests::fixture().to_string().as_bytes())
            .unwrap()
            .skills
            .remove(0);
        let pkg = Package {
            zip: vec![],
            files: BTreeMap::from([("SKILL.md".into(), b"old".to_vec())]),
        };
        (t, m, skill, pkg)
    }
    #[test]
    fn migrates_an_intact_copy_and_refuses_modified_files() {
        let (t, legacy, skill, package) = fixture();
        let shared = Managed { root: t.path().join("shared/skills"), data: t.path().join("shared") };
        shared.change(&skill, Some(&package)).unwrap();
        let links = crate::local_links::LocalLinks {
            shared: shared.root.clone(), custom: t.path().join("custom"),
            state: t.path().join("shared/links.json"),
            targets: BTreeMap::from([("codex".into(), legacy.root.clone())]),
        };
        legacy.change(&skill, Some(&package)).unwrap();
        fs::write(legacy.root.join(&skill.id).join("SKILL.md"), "user edit").unwrap();
        assert!(legacy.migrate(&skill.id, "codex", &links).is_err());
        assert_eq!(fs::read(legacy.root.join(&skill.id).join("SKILL.md")).unwrap(), b"user edit");
        fs::write(legacy.root.join(&skill.id).join("SKILL.md"), "old").unwrap();
        legacy.migrate(&skill.id, "codex", &links).unwrap();
        assert!(links.intact(&skill.id, "codex"));
        assert!(legacy.records().unwrap().codex.is_empty());
        assert_eq!(fs::read(legacy.root.join(&skill.id).join("SKILL.md")).unwrap(), b"old");
    }
    #[test]
    fn interrupted_migration_restores_the_original_copy() {
        let (t, legacy, skill, package) = fixture();
        legacy.change(&skill, Some(&package)).unwrap();
        let shared = Managed { root: t.path().join("shared/skills"), data: t.path().join("shared") };
        shared.change(&skill, Some(&package)).unwrap();
        let links = crate::local_links::LocalLinks { shared: shared.root.clone(), custom: t.path().join("custom"), state: t.path().join("shared/links.json"), targets: BTreeMap::from([("codex".into(), legacy.root.clone())]) };
        let previous = legacy.records().unwrap().codex[&skill.id].clone();
        save(&legacy.data.join("migration.json"), &MigrationJournal { id: skill.id.clone(), client: "codex".into(), previous }).unwrap();
        fs::rename(legacy.root.join(&skill.id), legacy.root.join(format!(".kiword-migration-{}", skill.id))).unwrap();
        links.register(&skill.id, "codex").unwrap();
        legacy.recover_migration(&links).unwrap();
        assert!(!links.intact(&skill.id, "codex"));
        assert!(legacy.intact(&legacy.records().unwrap().codex[&skill.id]));
        assert!(shared.root.join(&skill.id).exists());
    }
    #[test]
    fn refuses_foreign_changed_missing_and_extra_files() {
        let (_t, m, mut skill, mut pkg) = fixture();
        let target = m.root.join(&skill.id);
        fs::create_dir_all(&target).unwrap();
        assert!(m.change(&skill, Some(&pkg)).is_err());
        fs::remove_dir(&target).unwrap();
        m.change(&skill, Some(&pkg)).unwrap();
        fs::write(target.join("extra"), "user").unwrap();
        assert!(m.change(&skill, None).is_err());
        fs::remove_file(target.join("extra")).unwrap();
        fs::remove_file(target.join("SKILL.md")).unwrap();
        assert!(m.change(&skill, None).is_err());
        fs::write(target.join("SKILL.md"), "user").unwrap();
        assert!(m.change(&skill, Some(&pkg)).is_err());
        fs::write(target.join("SKILL.md"), "old").unwrap();
        skill.version = "2.0.0".into();
        pkg.files.insert("SKILL.md".into(), b"new".to_vec());
        m.change(&skill, Some(&pkg)).unwrap();
        assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"new");
        m.change(&skill, None).unwrap();
        assert!(!target.exists());
    }
    #[test]
    fn junk_files_do_not_change_integrity_and_are_cleaned_on_update() {
        let (_t, m, mut skill, mut pkg) = fixture();
        pkg.files.insert("scripts/run.py".into(), b"pass".to_vec());
        m.change(&skill, Some(&pkg)).unwrap();
        let target = m.root.join(&skill.id);
        let junk = ["Thumbs.db", "desktop.ini", ".DS_Store", "._x", "__pycache__/a.pyc", "scripts/__pycache__/a.pyc"];
        for file in junk {
            let path = target.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"junk").unwrap();
        }
        assert!(m.intact(&m.records().unwrap().codex[&skill.id]));
        skill.version = "2.0.0".into();
        pkg.files.insert("SKILL.md".into(), b"updated".to_vec());
        m.change(&skill, Some(&pkg)).unwrap();
        assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"updated");
        for file in junk {
            assert!(!target.join(file).exists());
        }
        assert!(fs::read_dir(&m.root).unwrap().all(|entry| {
            !entry.unwrap().file_name().to_string_lossy().starts_with(".kiword-")
        }));
        fs::write(target.join("THUMBS.DB"), b"junk").unwrap();
        m.change(&skill, None).unwrap();
        assert_eq!(fs::read_dir(&m.root).unwrap().count(), 0);
    }

    #[test]
    fn non_junk_extra_and_manifest_named_files_still_count_as_changes() {
        let (_t, m, skill, mut pkg) = fixture();
        pkg.files.insert("desktop.ini".into(), b"official".to_vec());
        pkg.files.insert("__pycache__/tracked".into(), b"tracked".to_vec());
        m.change(&skill, Some(&pkg)).unwrap();
        let target = m.root.join(&skill.id);
        let record = &m.records().unwrap().codex[&skill.id];
        assert!(m.intact(record));
        fs::write(target.join("notes.txt"), b"user").unwrap();
        assert!(!m.intact(record));
        fs::remove_file(target.join("notes.txt")).unwrap();
        assert!(m.intact(record));
        fs::write(target.join("desktop.ini"), b"changed").unwrap();
        assert!(!m.intact(record));
        fs::write(target.join("desktop.ini"), b"official").unwrap();
        fs::remove_file(target.join("__pycache__/tracked")).unwrap();
        assert!(!m.intact(record));
    }

    #[test]
    fn quarantine_refuses_an_intact_skill() {
        let (t, m, skill, pkg) = fixture();
        m.change(&skill, Some(&pkg)).unwrap();
        let records = m.data.join("records.json");
        let before = fs::read(&records).unwrap();
        let backups = t.path().join("backups");
        assert_eq!(m.quarantine(&skill.id, &backups, "shared").unwrap_err(), "nothing to reset");
        assert_eq!(fs::read(records).unwrap(), before);
        assert_eq!(fs::read(m.root.join(&skill.id).join("SKILL.md")).unwrap(), b"old");
        assert!(!backups.exists());
    }

    #[test]
    fn quarantine_preserves_modified_contents_and_removes_the_record() {
        let (t, m, skill, pkg) = fixture();
        m.change(&skill, Some(&pkg)).unwrap();
        let target = m.root.join(&skill.id);
        fs::write(target.join("SKILL.md"), b"user edit").unwrap();
        fs::create_dir(target.join("personal")).unwrap();
        fs::write(target.join("personal/notes"), b"notes").unwrap();
        let backups = t.path().join("backups");
        let dest = m.quarantine(&skill.id, &backups, "shared").unwrap().unwrap();
        assert_eq!(dest.parent(), Some(backups.as_path()));
        let name = dest.file_name().unwrap().to_str().unwrap();
        let prefix = format!("{}-", skill.id);
        let seconds = name.strip_prefix(prefix.as_str()).unwrap().strip_suffix("-shared").unwrap();
        assert!(seconds.parse::<u64>().is_ok());
        assert_eq!(fs::read(dest.join("SKILL.md")).unwrap(), b"user edit");
        assert_eq!(fs::read(dest.join("personal/notes")).unwrap(), b"notes");
        assert!(!target.exists());
        assert!(!m.records().unwrap().codex.contains_key(&skill.id));
    }

    #[test]
    fn quarantine_clears_a_record_for_a_missing_directory() {
        let (t, m, skill, pkg) = fixture();
        m.change(&skill, Some(&pkg)).unwrap();
        fs::remove_dir_all(m.root.join(&skill.id)).unwrap();
        let backups = t.path().join("backups");
        assert_eq!(m.quarantine(&skill.id, &backups, "codex").unwrap(), None);
        assert!(!m.records().unwrap().codex.contains_key(&skill.id));
        assert!(!backups.exists());
    }

    #[test]
    fn quarantine_refuses_an_unmanaged_directory() {
        let (t, m, skill, _pkg) = fixture();
        let target = m.root.join(&skill.id);
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("notes"), b"personal").unwrap();
        let backups = t.path().join("backups");
        assert_eq!(m.quarantine(&skill.id, &backups, "shared").unwrap_err(), "unmanaged skill");
        assert_eq!(fs::read(target.join("notes")).unwrap(), b"personal");
        assert!(!backups.exists());
        assert!(!m.data.join("records.json").exists());
    }

    #[test]
    fn quarantine_rejects_invalid_identifiers_and_kinds() {
        let (t, m, skill, _pkg) = fixture();
        let backups = t.path().join("backups");
        assert_eq!(m.quarantine("../other", &backups, "shared").unwrap_err(), "invalid skill identifier");
        assert_eq!(m.quarantine(&skill.id, &backups, "other").unwrap_err(), "invalid backup kind");
        assert!(!backups.exists());
    }

    #[test]
    fn quarantine_keeps_the_directory_and_record_when_backups_is_a_file() {
        let (t, m, skill, pkg) = fixture();
        m.change(&skill, Some(&pkg)).unwrap();
        let file = m.root.join(&skill.id).join("SKILL.md");
        fs::write(&file, b"user edit").unwrap();
        let records = m.data.join("records.json");
        let before = fs::read(&records).unwrap();
        let backups = t.path().join("backups");
        fs::write(&backups, b"occupied").unwrap();
        assert!(m.quarantine(&skill.id, &backups, "claude-code").is_err());
        assert_eq!(fs::read(records).unwrap(), before);
        assert_eq!(fs::read(file).unwrap(), b"user edit");
        assert_eq!(fs::read(backups).unwrap(), b"occupied");
    }

    #[cfg(unix)]
    #[test]
    fn quarantine_refuses_a_symbolic_link_target() {
        let (t, m, skill, pkg) = fixture();
        m.change(&skill, Some(&pkg)).unwrap();
        let target = m.root.join(&skill.id);
        let other = t.path().join("other");
        fs::rename(&target, &other).unwrap();
        fs::write(other.join("SKILL.md"), b"personal").unwrap();
        std::os::unix::fs::symlink(&other, &target).unwrap();
        let backups = t.path().join("backups");
        assert_eq!(m.quarantine(&skill.id, &backups, "shared").unwrap_err(), "unexpected symbolic link");
        assert!(fs::symlink_metadata(target).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(other.join("SKILL.md")).unwrap(), b"personal");
        assert!(m.records().unwrap().codex.contains_key(&skill.id));
        assert!(!backups.exists());
    }

    #[test]
    fn remove_export_deletes_zip_and_record_and_tolerates_missing_zip() {
        let (_t, m, skill, mut pkg) = fixture();
        pkg.zip = b"zip".to_vec();
        let record = m.export(&skill, &pkg).unwrap();
        m.remove_export(&skill.id).unwrap();
        assert!(!record.location.exists());
        assert!(m.records().unwrap().claude_exports.is_empty());
        // A zip removed externally still clears the stale record successfully.
        let record = m.export(&skill, &pkg).unwrap();
        fs::remove_file(&record.location).unwrap();
        m.remove_export(&skill.id).unwrap();
        assert!(m.records().unwrap().claude_exports.is_empty());
        // An unknown id fails loudly.
        assert!(m.remove_export(&skill.id).is_err());
    }
    #[test]
    fn claude_code_root_journals_recovery_and_refuses_foreign_uninstall() {
        let t = tempfile::tempdir().unwrap();
        let (_, _, skill, pkg) = fixture();
        let m = Managed {
            root: crate::clients::claude_code_skills_dir(&t.path().join("home")),
            data: t.path().join("data").join("claude-code"),
        };
        // Install lands under ~/.claude/skills/<id> and is recorded intact.
        m.change(&skill, Some(&pkg)).unwrap();
        let target = m.root.join(&skill.id);
        assert_eq!(
            target,
            t.path()
                .join("home")
                .join(".claude")
                .join("skills")
                .join(&skill.id)
        );
        let record = m.records().unwrap().codex[&skill.id].clone();
        assert!(m.intact(&record));
        // A journal left mid-transaction rolls the folder back to the old state.
        let work = m.root.join(".kiword-test");
        fs::create_dir(&work).unwrap();
        fs::rename(&target, work.join("old")).unwrap();
        let mut next = record.clone();
        next.skill.version = "2.0.0".into();
        next.files.insert("SKILL.md".into(), digest(b"new"));
        save(
            &m.data.join("pending.json"),
            &Journal {
                id: skill.id.clone(),
                work: ".kiword-test".into(),
                old: Some(record),
                new: Some(next),
            },
        )
        .unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("SKILL.md"), "new").unwrap();
        m.recover().unwrap();
        assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"old");
        assert!(m.intact(&m.records().unwrap().codex[&skill.id]));
        // Uninstall refuses a user-modified folder and deletes nothing.
        fs::write(target.join("SKILL.md"), "user").unwrap();
        assert!(m.change(&skill, None).is_err());
        assert!(target.join("SKILL.md").exists());
    }
    #[test]
    fn export_tracks_only_the_zip_and_preserves_previous_record_on_failure() {
        let (_t, m, skill, mut pkg) = fixture();
        pkg.zip = b"verified zip bytes".to_vec();
        let record = m.export(&skill, &pkg).unwrap();
        assert_eq!(fs::read(record.location).unwrap(), pkg.zip);
        assert!(m.records().unwrap().codex.is_empty());
        let broken = Managed {
            root: m.root.clone(),
            data: m.data.join("records.json"),
        };
        assert!(broken.export(&skill, &pkg).is_err());
        assert_eq!(
            m.records().unwrap().claude_exports[&skill.id].skill.version,
            skill.version
        );
    }
    #[test]
    fn interrupted_replacement_restores_previous_record_and_files() {
        for replaced in [false, true] {
            let (_t, m, skill, pkg) = fixture();
            m.change(&skill, Some(&pkg)).unwrap();
            let target = m.root.join(&skill.id);
            let work = m.root.join(".kiword-test");
            fs::create_dir(&work).unwrap();
            let old = m.records().unwrap().codex.remove(&skill.id).unwrap();
            let mut next = old.clone();
            next.skill.version = "2.0.0".into();
            next.files.insert("SKILL.md".into(), digest(b"new"));
            save(
                &m.data.join("pending.json"),
                &Journal {
                    id: skill.id.clone(),
                    work: ".kiword-test".into(),
                    old: Some(old),
                    new: Some(next),
                },
            )
            .unwrap();
            fs::rename(&target, work.join("old")).unwrap();
            if replaced {
                fs::create_dir(&target).unwrap();
                fs::write(target.join("SKILL.md"), "new").unwrap();
            }
            m.recover().unwrap();
            assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"old");
            assert!(m.intact(&m.records().unwrap().codex[&skill.id]));
        }
    }
}
