// Adapted from Graphify 0.9.124 (1adfe176), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_minimax_install.py
//! MiniMax Code loads skills from ~/.minimax/skills (user) and
//! .minimax/skills (project); the installer treats it as the kimi
//! skill-only platform: the claude skill bundle at those two places.
use graphicle::install::{self, Options};
use std::path::{Path, PathBuf};

fn project_skill(project: &Path) -> PathBuf {
    project.join(".minimax/skills/graphicle/SKILL.md")
}

fn user_skill(home: &Path) -> PathBuf {
    home.join(".minimax/skills/graphicle/SKILL.md")
}

fn options(tmp: &Path, project: bool) -> Options {
    let project_dir = tmp.join("project");
    std::fs::create_dir_all(&project_dir).unwrap();
    Options {
        home: tmp.join("home"),
        project_dir,
        project,
        windows: false,
        claude_config_dir: Some(tmp.join("config")),
        local_appdata: None,
        executable: Some("graphicle-graph".into()),
        strict: false,
    }
}

#[test]
fn minimax_is_a_platform() {
    assert!(install::platforms().contains(&"minimax".to_string()));
}

#[test]
fn minimax_install_user_writes_to_minimax_skills() {
    let dir = tempfile::tempdir().unwrap();
    let o = options(dir.path(), false);
    install::install("minimax", &o).unwrap();
    let skill = user_skill(&o.home);
    assert!(skill.is_file());
    assert!(skill.parent().unwrap().join("references").is_dir());
    assert!(!project_skill(&o.project_dir).exists());
    assert!(!o.project_dir.join("AGENTS.md").exists());
}

#[test]
fn minimax_install_project_writes_to_dot_minimax_skills_only() {
    let dir = tempfile::tempdir().unwrap();
    let o = options(dir.path(), true);
    install::install("minimax", &o).unwrap();
    let skill = project_skill(&o.project_dir);
    assert!(skill.is_file());
    assert!(skill.parent().unwrap().join("references").is_dir());
    assert!(!user_skill(&o.home).exists());
    assert!(!o.project_dir.join("AGENTS.md").exists());
    assert_eq!(install::destination("minimax", &o).unwrap(), skill);
    install::uninstall("minimax", &o).unwrap();
    assert!(!skill.exists());
}
