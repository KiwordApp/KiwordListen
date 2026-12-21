//! Validation of the official, untrusted release catalog.
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Catalog {
    pub schema_version: u32,
    pub categories: Vec<String>,
    pub skills: Vec<Skill>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
pub struct Skill {
    pub id: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub group: String,
    pub agents: Vec<String>,
    pub mcp: Vec<String>,
    pub url: String,
    pub sha256: String,
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

impl Catalog {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let catalog: Self = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        if catalog.schema_version != 1 {
            return Err("unsupported catalog schema".into());
        }
        let mut categories = HashSet::new();
        for category in &catalog.categories {
            if !identifier(category) || !categories.insert(category) {
                return Err("invalid or duplicate category".into());
            }
        }
        let mut ids = HashSet::new();
        for skill in &catalog.skills {
            let url = url::Url::parse(&skill.url).map_err(|_| "invalid asset URL")?;
            let expected_prefix = "/KiwordApp/KiwordListen-skills/releases/download/";
            if !identifier(&skill.id)
                || !package::component(&skill.id)
                || !ids.insert(&skill.id)
                || semver::Version::parse(&skill.version).is_err()
                || skill.name.trim().is_empty()
                || skill.description.trim().is_empty()
                || !categories.contains(&skill.category)
                || !identifier(&skill.group)
                || skill.agents.is_empty()
                || skill.agents.iter().any(|a| {
                    a != "codex" && a != "claude" && a != "claude-code" && a != "workbuddy"
                })
                || skill.mcp.iter().any(|m| m.trim().is_empty())
                || url.scheme() != "https"
                || url.host_str() != Some("github.com")
                || url.port().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || !url.path().starts_with(expected_prefix)
                || url.path().split('/').count() != 7
                || url.path().contains('%')
                || url.path().contains("//")
                || !url
                    .path()
                    .ends_with(&format!("/{}-{}.zip", skill.id, skill.version))
                || skill.sha256.len() != 64
                || !skill.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return Err(format!("invalid skill: {}", skill.id));
            }
        }
        Ok(catalog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    pub(crate) fn fixture() -> Value {
        json!({"schemaVersion":1,"categories":["meeting","new-category"],"skills":[{
            "id":"meeting-recap","version":"1.0.0","name":"Recap","description":"Summary",
            "category":"new-category","group":"after","agents":["codex"],"mcp":[],
            "url":"https://github.com/KiwordApp/KiwordListen-skills/releases/download/v1/meeting-recap-1.0.0.zip",
            "sha256":"a".repeat(64)
        }]})
    }
    fn valid(value: &Value) -> bool {
        Catalog::parse(value.to_string().as_bytes()).is_ok()
    }
    #[test]
    fn validates_schema_and_untrusted_fields() {
        let original = fixture();
        assert!(valid(&original));
        let mut duplicate = original.clone();
        duplicate["skills"]
            .as_array_mut()
            .unwrap()
            .push(original["skills"][0].clone());
        assert!(!valid(&duplicate));
        let mut schema = original.clone();
        schema["schemaVersion"] = json!(2);
        assert!(!valid(&schema));
        let mut url = original.clone();
        url["skills"][0]["url"] = json!("https://evil.example/file.zip");
        assert!(!valid(&url));
        let mut version = original;
        version["skills"][0]["version"] = json!("1.02.0");
        assert!(!valid(&version));
    }
    #[test]
    fn accepts_claude_code_agent_and_rejects_unknown_agents() {
        let mut accepted = fixture();
        accepted["skills"][0]["agents"] = json!(["codex", "claude-code"]);
        assert!(valid(&accepted));
        let mut claude_code_only = fixture();
        claude_code_only["skills"][0]["agents"] = json!(["claude-code"]);
        assert!(valid(&claude_code_only));
        let mut workbuddy = fixture();
        workbuddy["skills"][0]["agents"] = json!(["codex", "workbuddy"]);
        assert!(valid(&workbuddy));
        let mut rejected = fixture();
        rejected["skills"][0]["agents"] = json!(["codex", "warp"]);
        assert!(!valid(&rejected));
    }
}
pub mod clients;
pub mod custom;
pub mod managed;
pub mod local_links;
pub mod package;
pub mod records;
pub mod release;
