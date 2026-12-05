use crate::{Catalog, Skill};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[specta(rename = "SkillRecord")]
pub struct Record {
    pub skill: Skill,
    pub location: PathBuf,
    pub files: BTreeMap<String, String>,
}

#[derive(Default, Debug, Serialize, Deserialize, specta::Type)]
pub struct Records {
    pub codex: BTreeMap<String, Record>,
    pub claude_exports: BTreeMap<String, Record>,
}

#[derive(Debug, PartialEq)]
pub enum Availability {
    Current,
    Update,
    NewZip,
    Removed,
    Modified,
}

impl Record {
    pub fn availability(
        &self,
        catalog: &Catalog,
        exported: bool,
        files_match: bool,
    ) -> Availability {
        let Some(listed) = catalog.skills.iter().find(|s| s.id == self.skill.id) else {
            return Availability::Removed;
        };
        if !exported && !files_match {
            return Availability::Modified;
        }
        if let (Ok(new), Ok(old)) = (
            Version::parse(&listed.version),
            Version::parse(&self.skill.version),
        ) {
            if new.cmp_precedence(&old).is_gt() {
                return if exported {
                    Availability::NewZip
                } else {
                    Availability::Update
                };
            }
        }
        Availability::Current
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_each_installed_or_exported_version_separately() {
        let mut catalog = Catalog::parse(crate::tests::fixture().to_string().as_bytes()).unwrap();
        let record = Record {
            skill: catalog.skills[0].clone(),
            location: "recap".into(),
            files: Default::default(),
        };
        assert_eq!(
            record.availability(&catalog, false, true),
            Availability::Current
        );
        catalog.skills[0].version = "1.10.0".into();
        assert_eq!(
            record.availability(&catalog, false, true),
            Availability::Update
        );
        assert_eq!(
            record.availability(&catalog, true, true),
            Availability::NewZip
        );
        assert_eq!(
            record.availability(&catalog, false, false),
            Availability::Modified
        );
        catalog.skills.clear();
        assert_eq!(
            record.availability(&catalog, false, true),
            Availability::Removed
        );
    }
}
