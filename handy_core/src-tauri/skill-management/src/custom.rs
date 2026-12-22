//! User-owned Skills, kept separate from the official release catalog.
use crate::{identifier, release::save};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, specta::Type)]
pub struct CustomSkill {
    pub id: String,
    pub description: String,
    pub body: String,
    /// Category the library groups this Skill under. Records written before
    /// this field existed deserialize to an empty string and fall back to a
    /// neutral category in the UI.
    #[serde(default)]
    pub category: String,
}

pub struct CustomStore {
    pub root: PathBuf,
    pub state: PathBuf,
}

fn render(skill: &CustomSkill) -> Result<String, String> {
    let description = serde_json::to_string(skill.description.trim()).map_err(|e| e.to_string())?;
    Ok(format!("---\nname: {}\ndescription: {}\n---\n\n{}\n", skill.id, description, skill.body))
}

/// Rejects names and payloads that must never reach disk, so a caller can
/// check a user-owned Skill before touching any other install of the same id.
pub fn validate(skill: &CustomSkill) -> Result<(), String> {
    if !identifier(&skill.id) || skill.id.len() > 64 || !crate::package::component(&skill.id) {
        return Err("invalid skill name".into());
    }
    if skill.description.trim().is_empty()
        || skill.description.len() > 1024
        || skill.body.len() > 1024 * 1024
    {
        return Err("invalid skill description or content".into());
    }
    if skill.category.len() > 64 {
        return Err("invalid skill category".into());
    }
    Ok(())
}

impl CustomStore {
    fn records(&self) -> Result<BTreeMap<String, CustomSkill>, String> {
        match fs::read(&self.state) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn list(&self) -> Result<BTreeMap<String, CustomSkill>, String> {
        let mut records = self.records()?;
        for (id, skill) in &mut records {
            if !identifier(id) || id != &skill.id { return Err("invalid user skill record".into()); }
            let dir = self.root.join(id);
            let meta = fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
            if !meta.is_dir() || meta.file_type().is_symlink() { return Err("user skill directory changed".into()); }
            let file = dir.join("SKILL.md");
            let meta = fs::symlink_metadata(&file).map_err(|e| e.to_string())?;
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 1024 * 1024 + 4096 { return Err("user skill file changed".into()); }
            let content = fs::read_to_string(file).map_err(|e| e.to_string())?;
            let prefix = format!("---\nname: {id}\ndescription: ");
            let rest = content.strip_prefix(&prefix).ok_or("user skill frontmatter changed")?;
            let (description, body) = rest.split_once("\n---\n\n").ok_or("user skill frontmatter changed")?;
            skill.description = serde_json::from_str(description).map_err(|_| "user skill description changed")?;
            skill.body = body.strip_suffix('\n').unwrap_or(body).to_string();
        }
        Ok(records)
    }

    pub fn put(&self, skill: CustomSkill) -> Result<(), String> {
        validate(&skill)?;
        let mut records = self.records()?;
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let root = fs::symlink_metadata(&self.root).map_err(|e| e.to_string())?;
        if root.file_type().is_symlink() || !root.is_dir() {
            return Err("invalid user skill storage directory".into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if root.file_attributes() & 1024 != 0 { return Err("invalid user skill storage directory".into()); }
        }
        let dir = self.root.join(&skill.id);
        if records.contains_key(&skill.id) {
            let metadata = fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err("user skill directory changed".into());
            }
            let file = fs::symlink_metadata(dir.join("SKILL.md")).map_err(|e| e.to_string())?;
            if file.file_type().is_symlink() || !file.is_file() {
                return Err("user skill file changed".into());
            }
            // Disk is the source of truth: an edit made outside Kiword Listen
            // (for example by another agent) is accepted and overwritten here.
        } else {
            fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
            fs::create_dir(&dir).map_err(|_| "skill name already exists".to_string())?;
        }
        let markdown = render(&skill)?;
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        temp.write_all(markdown.as_bytes())
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|e| e.to_string())?;
        temp.persist(dir.join("SKILL.md"))
            .map_err(|e| e.to_string())?;
        records.insert(skill.id.clone(), skill);
        save(&self.state, &records)
    }

    /// Deletes a user-owned Skill and its record, restoring the record first if
    /// the state file cannot be written so `list` never points at a missing
    /// directory.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut records = self.records()?;
        if !records.contains_key(id) {
            return Err("unknown user skill".into());
        }
        let dir = self.root.join(id);
        let metadata = fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("user skill directory changed".into());
        }
        let backup = self.root.join(format!(".kiword-removed-{id}"));
        fs::rename(&dir, &backup).map_err(|e| e.to_string())?;
        records.remove(id);
        if let Err(error) = save(&self.state, &records) {
            let _ = fs::rename(&backup, &dir);
            return Err(error);
        }
        fs::remove_dir_all(&backup).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creates_and_edits_without_overwriting_other_skills() {
        let dir = tempfile::tempdir().unwrap();
        let store = CustomStore {
            root: dir.path().join("skills"),
            state: dir.path().join("state/custom.json"),
        };
        let mut skill = CustomSkill {
            id: "personal-example".into(),
            description: "Example".into(),
            body: "First".into(),
            category: "meeting".into(),
        };
        store.put(skill.clone()).unwrap();
        fs::create_dir(store.root.join("foreign")).unwrap();
        fs::write(store.root.join("foreign/SKILL.md"), "do not touch").unwrap();
        skill.id = "foreign".into();
        assert!(store.put(skill.clone()).is_err());
        assert_eq!(
            fs::read_to_string(store.root.join("foreign/SKILL.md")).unwrap(),
            "do not touch"
        );
        skill.id = "personal-example".into();
        skill.body = "Updated".into();
        store.put(skill).unwrap();
        assert!(
            fs::read_to_string(store.root.join("personal-example/SKILL.md"))
                .unwrap()
                .contains("Updated")
        );
        assert_eq!(store.list().unwrap()["personal-example"].body, "Updated");
        // The category round-trips through the state file.
        assert_eq!(store.list().unwrap()["personal-example"].category, "meeting");
        let path = store.root.join("personal-example/SKILL.md");
        let externally_edited = fs::read_to_string(&path).unwrap().replace("Updated", "External change");
        fs::write(&path, &externally_edited).unwrap();
        // An edit made outside Kiword Listen is listed as-is, then accepted and
        // overwritten on the next save (disk is the source of truth).
        assert_eq!(store.list().unwrap()["personal-example"].body, "External change");
        let stale = CustomSkill {
            id: "personal-example".into(),
            description: "Example".into(),
            body: "Stale edit".into(),
            category: "meeting".into(),
        };
        store.put(stale).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("Stale edit"));
    }

    #[test]
    fn remove_deletes_the_skill_and_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let store = CustomStore {
            root: dir.path().join("skills"),
            state: dir.path().join("state/custom.json"),
        };
        let skill = CustomSkill {
            id: "personal-example".into(),
            description: "Example".into(),
            body: "Body".into(),
            category: "other".into(),
        };
        store.put(skill).unwrap();
        store.remove("personal-example").unwrap();
        assert!(!store.root.join("personal-example").exists());
        assert!(store.list().unwrap().is_empty());
        // Removing an unknown skill is an error, not a silent no-op.
        assert!(store.remove("personal-example").is_err());
    }
}
