//! Mirrors Graphify 0.9.112 (252fdd74) `tests/test_claude_md.py`: the Claude
//! section goes to the file Claude Code reads. Its default instruction-file
//! mode reads a project's AGENTS.md only when no CLAUDE.md-style file exists
//! in the project or any folder above it, so a new CLAUDE.md beside an
//! AGENTS.md would hide that AGENTS.md.
use graphicle::install;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const MARKER: &str = "## graphicle";

/// A project whose ancestors hold no instruction file, or `None` (the case is
/// skipped) when the test machine has one above the temporary folder.
fn isolated(tmp: &Path) -> Option<PathBuf> {
    let root = fs::canonicalize(tmp).unwrap();
    for d in root.ancestors().skip(1) {
        for name in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
            if d.join(name).is_file() {
                return None;
            }
        }
    }
    let project = tmp.join("home").join("repo");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(tmp.join("config")).unwrap();
    Some(project)
}

fn options(tmp: &Path, project_dir: &Path, project: bool, config: &Path) -> Value {
    json!({
        "home": tmp.join("userhome"),
        "project_dir": project_dir,
        "project": project,
        "windows": false,
        "claude_config_dir": config,
        "local_appdata": null,
        "executable": "graphicle-graph",
        "strict": false,
    })
}

fn configure(tmp: &Path, project: &Path, remove: bool) -> Vec<String> {
    configure_with(tmp, project, remove, &tmp.join("config"))
}

fn configure_with(tmp: &Path, project: &Path, remove: bool, config: &Path) -> Vec<String> {
    let request = json!({
        "action": "configure", "platform": "claude", "remove": remove,
        "options": options(tmp, project, false, config),
    });
    let out = install::dispatch(&request).unwrap();
    serde_json::from_value(out).unwrap_or_default()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn test_install_writes_agents_md_when_claude_reads_it() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let agents = project.join("AGENTS.md");
    fs::write(&agents, "# Project rules\n\nKeep this.\n").unwrap();
    configure(tmp.path(), &project, false);
    assert!(!project.join("CLAUDE.md").exists());
    let content = read(&agents);
    assert!(content.contains("Keep this."));
    assert_eq!(content.matches(MARKER).count(), 1);
    // The AGENTS.md block is written, not the CLAUDE.md one.
    let block = install::always_on("agents-md").unwrap();
    assert!(content.contains(block.trim()));
}

#[test]
fn test_install_writes_dot_claude_agents_md() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let agents = project.join(".claude").join("AGENTS.md");
    fs::create_dir_all(agents.parent().unwrap()).unwrap();
    fs::write(&agents, "# Rules\n").unwrap();
    configure(tmp.path(), &project, false);
    assert!(!project.join("CLAUDE.md").exists());
    assert!(read(&agents).contains(MARKER));
}

#[test]
fn test_install_prefers_existing_claude_md_over_agents_md() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    fs::write(project.join("AGENTS.md"), "# Agents\n").unwrap();
    fs::write(project.join("CLAUDE.md"), "# Claude\n").unwrap();
    configure(tmp.path(), &project, false);
    assert!(read(&project.join("CLAUDE.md")).contains(MARKER));
    assert_eq!(read(&project.join("AGENTS.md")), "# Agents\n");
}

#[test]
fn test_install_writes_existing_dot_claude_claude_md() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    fs::write(project.join("AGENTS.md"), "# Agents\n").unwrap();
    let target = project.join(".claude").join("CLAUDE.md");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "# Claude\n").unwrap();
    configure(tmp.path(), &project, false);
    assert!(!project.join("CLAUDE.md").exists());
    assert!(read(&target).contains(MARKER));
    assert_eq!(read(&project.join("AGENTS.md")), "# Agents\n");
}

#[test]
fn test_install_uses_claude_md_when_an_ancestor_has_one() {
    for ancestor_file in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
        let tmp = tempfile::tempdir().unwrap();
        let Some(project) = isolated(tmp.path()) else {
            return;
        };
        let marker = project.parent().unwrap().join(ancestor_file);
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, "# Ancestor\n").unwrap();
        fs::write(project.join("AGENTS.md"), "# Agents\n").unwrap();
        configure(tmp.path(), &project, false);
        assert!(
            read(&project.join("CLAUDE.md")).contains(MARKER),
            "{ancestor_file}"
        );
        assert_eq!(read(&project.join("AGENTS.md")), "# Agents\n");
    }
}

#[test]
fn test_uninstall_removes_section_from_dot_claude_claude_md() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let target = project.join(".claude").join("CLAUDE.md");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "# Claude\n").unwrap();
    configure(tmp.path(), &project, false);
    configure(tmp.path(), &project, true);
    assert!(!read(&target).contains(MARKER));
}

#[test]
fn test_uninstall_leaves_agents_md_section() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let agents = project.join("AGENTS.md");
    fs::write(&agents, "# Rules\n").unwrap();
    configure(tmp.path(), &project, false);
    let messages = configure(tmp.path(), &project, true);
    assert!(read(&agents).contains(MARKER));
    assert!(
        messages
            .iter()
            .any(|m| m.contains("AGENTS.md") && m.contains("left in place")),
        "{messages:?}"
    );
}

#[test]
fn test_install_ignores_user_level_claude_md() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let user_dir = project.parent().unwrap().join(".claude");
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(user_dir.join("CLAUDE.md"), "# User memory\n").unwrap();
    let agents = project.join("AGENTS.md");
    fs::write(&agents, "# Agents\n").unwrap();
    configure_with(tmp.path(), &project, false, &user_dir);
    assert!(!project.join("CLAUDE.md").exists());
    assert!(read(&agents).contains(MARKER));
}

#[test]
fn test_install_agents_md_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let agents = project.join("AGENTS.md");
    fs::write(&agents, "# Agents\n").unwrap();
    configure(tmp.path(), &project, false);
    let first = read(&agents);
    configure(tmp.path(), &project, false);
    assert_eq!(read(&agents), first);
    assert_eq!(first.matches(MARKER).count(), 1);
}

#[test]
fn test_project_install_registers_skill_in_agents_md() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(project) = isolated(tmp.path()) else {
        return;
    };
    let agents = project.join("AGENTS.md");
    fs::write(&agents, "# Agents\n").unwrap();
    let config = tmp.path().join("config");
    let request = json!({
        "action": "install", "platform": "claude",
        "options": options(tmp.path(), &project, true, &config),
    });
    install::dispatch(&request).unwrap();
    assert!(!project.join(".claude").join("CLAUDE.md").exists());
    assert!(!project.join("CLAUDE.md").exists());
    let content = read(&agents);
    assert!(content.contains(MARKER));
    assert!(content.contains(".claude/skills/graphicle/SKILL.md"));

    let request = json!({
        "action": "uninstall", "platform": "claude",
        "options": options(tmp.path(), &project, true, &config),
    });
    install::dispatch(&request).unwrap();
    let content = read(&agents);
    assert!(!content.contains(".claude/skills/graphicle/SKILL.md"));
    // The always-on section stays: other agents read it.
    assert!(content.contains(MARKER));
}
