use crate::{release::ReleaseStore, Skill};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Cursor, Read},
};

const DOWNLOAD: usize = 16 * 1024 * 1024;
const EXPANDED: usize = 32 * 1024 * 1024;

pub fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub struct Package {
    pub(crate) zip: Vec<u8>,
    pub(crate) files: BTreeMap<String, Vec<u8>>,
}

impl ReleaseStore {
    pub async fn package(&self, skill: &Skill) -> Result<Package, String> {
        let name = format!("{}-{}.zip", skill.id, skill.version);
        let bytes = self.asset(&skill.url, &name, DOWNLOAD).await?;
        Package::verify(skill, bytes)
    }
}

pub(crate) fn component(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.ends_with(['.', ' '])
        && !s
            .chars()
            .any(|c| c.is_control() || "<>:\"\\|?*".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}
impl Package {
    pub fn skill_markdown(&self) -> Result<String, String> {
        let bytes = self.files.get("SKILL.md").ok_or("missing SKILL.md")?;
        String::from_utf8(bytes.clone()).map_err(|e| e.to_string())
    }
    pub fn verify(skill: &Skill, zip: Vec<u8>) -> Result<Self, String> {
        if zip.len() > DOWNLOAD || !digest(&zip).eq_ignore_ascii_case(&skill.sha256) {
            return Err("package checksum mismatch".into());
        }
        let mut archive = zip::ZipArchive::new(Cursor::new(&zip)).map_err(|e| e.to_string())?;
        if archive.len() > 512 {
            return Err("too many archive entries".into());
        }
        let mut files = BTreeMap::new();
        let mut names = std::collections::HashSet::new();
        let mut total = 0;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
            let name = entry
                .name()
                .map_err(|e| e.to_string())?
                .trim_end_matches('/')
                .to_owned();
            let is_dir = entry.is_dir();
            let kind = entry.unix_mode().unwrap_or(0) & 0o170000;
            if !matches!(kind, 0 | 0o040000 | 0o100000)
                || (kind == 0o040000 && !is_dir)
                || !name.split('/').all(component)
                || !names.insert(name.to_lowercase())
            {
                return Err("invalid archive entry".into());
            }
            if name == skill.id && is_dir {
                continue;
            }
            let relative = name
                .strip_prefix(&format!("{}/", skill.id))
                .ok_or("unexpected package root")?;
            if is_dir {
                continue;
            }
            let limit = (EXPANDED - total).min(8 * 1024 * 1024);
            if entry.size() > limit as u64 {
                return Err("archive exceeds limit".into());
            }
            let mut data = Vec::new();
            (&mut entry)
                .take(limit as u64 + 1)
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            if data.len() > limit || data.len() as u64 != entry.size() {
                return Err("invalid archive size".into());
            }
            total += data.len();
            files.insert(relative.to_owned(), data);
        }
        let source = files
            .get("SKILL.md")
            .and_then(|data| std::str::from_utf8(data).ok())
            .ok_or("missing SKILL.md")?;
        let mut lines = source.lines();
        if lines.next() != Some("---")
            || !lines
                .take_while(|l| *l != "---")
                .any(|l| l.strip_prefix("name:").map(str::trim) == Some(&skill.id))
        {
            return Err("unexpected SKILL.md name".into());
        }
        drop(archive);
        Ok(Self { zip, files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn only_accepts_intact_bounded_regular_files() {
        let build = |name: &str, size: usize, link: bool| {
            let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file("meeting-recap/SKILL.md", opts).unwrap();
            writer
                .write_all(b"---\nname: meeting-recap\n---\n")
                .unwrap();
            if link {
                writer.add_symlink(name, "elsewhere", opts).unwrap();
            } else {
                writer.start_file(name, opts).unwrap();
                writer.write_all(&vec![0; size]).unwrap();
            }
            writer.finish().unwrap().into_inner()
        };
        let mut skill = crate::Catalog::parse(crate::tests::fixture().to_string().as_bytes())
            .unwrap()
            .skills
            .remove(0);
        let bytes = build("meeting-recap/example", 1, false);
        assert!(Package::verify(&skill, bytes.clone()).is_err());
        skill.sha256 = digest(&bytes);
        assert!(Package::verify(&skill, bytes.clone()).is_ok());
        let truncated = bytes[..bytes.len() / 2].to_vec();
        for bad in [
            truncated,
            build("meeting-recap/../outside", 1, false),
            build("meeting-recap/link", 1, true),
            build("meeting-recap/large", 8 * 1024 * 1024 + 1, false),
        ] {
            skill.sha256 = digest(&bad);
            assert!(Package::verify(&skill, bad).is_err());
        }
    }
}
