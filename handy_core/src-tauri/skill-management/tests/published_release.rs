use listen_skill_management::{clients::skills_dir, managed::Managed, package::Package, Catalog};
use std::{env, fs, path::PathBuf};

/// Set LISTEN_RELEASE_ASSETS to a downloaded release and LISTEN_QA_PROJECT to a new test project.
#[test]
#[ignore = "requires downloaded release assets"]
fn verify_published_skill_packages() {
    let assets = PathBuf::from(env::var_os("LISTEN_RELEASE_ASSETS").unwrap());
    let project = PathBuf::from(env::var_os("LISTEN_QA_PROJECT").unwrap());
    fs::create_dir(&project).unwrap();
    let managed = Managed {
        root: skills_dir(&project),
        data: project.join("records"),
    };
    let catalog = Catalog::parse(&fs::read(assets.join("catalog.json")).unwrap()).unwrap();
    assert!(!catalog.skills.is_empty());
    for skill in catalog.skills {
        let zip = fs::read(assets.join(format!("{}-{}.zip", skill.id, skill.version))).unwrap();
        let package = Package::verify(&skill, zip).unwrap();
        if skill.agents.iter().any(|agent| agent == "codex") {
            managed.change(&skill, Some(&package)).unwrap();
            assert!(managed.intact(&managed.records().unwrap().codex[&skill.id]));
        }
        if skill.agents.iter().any(|agent| agent == "claude") {
            assert!(managed.export(&skill, &package).unwrap().location.is_file());
        }
    }
}
