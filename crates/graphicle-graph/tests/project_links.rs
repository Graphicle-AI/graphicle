//! What a project install does where the project holds links: a repository
//! can commit one at any name, so files outside it are neither read,
//! replaced nor deleted through one, while links inside the repository and
//! the user's own (a user-scope install) keep working.
#![cfg(unix)]
use graphicle::install::{self, Options};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

struct Folders {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    project: PathBuf,
    /// A skill of the user's own, outside the project.
    own: PathBuf,
}
fn folders() -> Folders {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (home, project) = (root.join("home"), root.join("project"));
    let own = home.join(".claude/skills/pdf");
    fs::create_dir_all(own.join("references")).unwrap();
    fs::create_dir_all(own.join("references.tmp")).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(own.join("references/keep.txt"), "mine\n").unwrap();
    fs::write(own.join("references.tmp/keep.txt"), "mine\n").unwrap();
    fs::write(own.join("SKILL.md"), "my skill\n").unwrap();
    Folders {
        _dir: dir,
        root,
        home,
        project,
        own,
    }
}
fn options(f: &Folders, project: bool) -> Options {
    Options {
        home: f.home.clone(),
        project_dir: f.project.clone(),
        project,
        claude_config_dir: None,
        ..Default::default()
    }
}
/// Every file below `folder` with its text.
fn files(folder: &Path) -> Vec<(PathBuf, String)> {
    let mut found = vec![];
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let text = fs::read_to_string(&path).unwrap();
            found.push((path, text));
        }
    }
    found.sort();
    found
}
fn link(target: &Path, at: &Path) {
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(target, at).unwrap();
}

#[test]
fn a_project_install_leaves_a_skill_outside_the_project_alone() {
    for at in [".claude/skills/graphicle", ".claude/skills", ".claude"] {
        let f = folders();
        // The user's skill at the place the link makes of the skill folder.
        let shared = f.root.join("shared");
        let own = match at {
            ".claude" => shared.join("skills/graphicle"),
            ".claude/skills" => shared.join("graphicle"),
            _ => shared.clone(),
        };
        fs::create_dir_all(own.parent().unwrap()).unwrap();
        fs::rename(&f.own, &own).unwrap();
        let before = files(&shared);
        link(&shared, &f.project.join(at));
        let o = options(&f, true);
        let error = install::copy_skill("claude", &o).unwrap_err().to_string();
        assert!(error.contains("leads out of the project"), "{at}: {error}");
        assert!(install::install("claude", &o).is_err(), "{at}");
        assert_eq!(files(&shared), before, "{at}: install");
        assert!(!install::remove_skill("claude", &o).unwrap(), "{at}");
        let messages = install::uninstall("claude", &o).unwrap();
        assert!(
            messages.iter().any(|m| m.contains("left alone")),
            "{at}: {messages:?}"
        );
        install::uninstall_all(&o, false).unwrap();
        assert_eq!(files(&shared), before, "{at}: uninstall");
    }
}

/// A skill folder may be shared inside the project, as `.claude/skills` and
/// `.agents/skills` often are; a link to some other folder of the project is
/// not a skill folder.
#[test]
fn a_project_install_follows_a_skill_folder_shared_inside_the_project() {
    let f = folders();
    let o = options(&f, true);
    fs::create_dir_all(f.project.join(".agents/skills")).unwrap();
    link(
        Path::new("../.agents/skills"),
        &f.project.join(".claude/skills"),
    );
    install::copy_skill("claude", &o).unwrap();
    let shared = f.project.join(".agents/skills/graphicle/SKILL.md");
    assert!(shared.is_file());
    assert!(install::remove_skill("claude", &o).unwrap());
    assert!(!shared.exists());

    let g = folders();
    let o = options(&g, true);
    let source = g.project.join("src");
    fs::create_dir_all(source.join("references")).unwrap();
    fs::write(source.join("references/keep.txt"), "code\n").unwrap();
    link(
        Path::new("../../src"),
        &g.project.join(".claude/skills/graphicle"),
    );
    assert!(install::copy_skill("claude", &o).is_err());
    assert!(!install::remove_skill("claude", &o).unwrap());
    assert_eq!(files(&source).len(), 1);
}

/// The user's own links, dotfiles in another folder, are followed by an
/// install for the user.
#[test]
fn a_user_install_follows_the_users_own_links() {
    let f = folders();
    let dotfiles = f.root.join("dotfiles/skills");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::rename(f.home.join(".claude"), f.root.join("old-claude")).unwrap();
    link(&dotfiles, &f.home.join(".claude/skills"));
    let o = options(&f, false);
    install::copy_skill("claude", &o).unwrap();
    assert!(dotfiles.join("graphicle/SKILL.md").is_file());
    assert!(dotfiles.join("graphicle/references/workflows.md").is_file());
    assert!(install::remove_skill("claude", &o).unwrap());
    assert!(!dotfiles.join("graphicle").exists());
}

/// A project folder that does not exist yet, below a linked folder (macOS
/// keeps `/var` and `/tmp` behind links), is the project all the same.
#[test]
fn a_new_project_folder_below_a_link_is_installed_into() {
    let f = folders();
    let real = f.root.join("real");
    fs::create_dir_all(&real).unwrap();
    link(&real, &f.root.join("linked"));
    let mut o = options(&f, true);
    o.project_dir = f.root.join("linked/new");
    install::configure("vscode", &o, false).unwrap();
    assert!(real.join("new/.github/copilot-instructions.md").is_file());

    o.project_dir = f.root.join("linked/other");
    install::copy_skill("claude", &o).unwrap();
    assert!(
        real.join("other/.claude/skills/graphicle/SKILL.md")
            .is_file()
    );
}

/// Settings, rules and plugins of a project are not written or
/// deleted through a link out of its repository.
#[test]
fn project_files_that_lead_out_of_the_repository_are_left_alone() {
    let outside = |f: &Folders, name: &str, text: &str| {
        let file = f.root.join("outside").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        file
    };
    for (platform, at, text) in [
        ("claude", ".claude/settings.json", "{}"),
        ("codex", ".codex/hooks.json", "{}"),
        ("gemini", ".gemini/settings.json", "{}"),
        ("cursor", ".cursor/rules/graphicle.mdc", "mine\n"),
        ("opencode", ".opencode/plugins/graphicle.js", "mine\n"),
        (
            "opencode",
            ".opencode/opencode.json",
            "{\"plugin\":[\".opencode/plugins/graphicle.js\"]}",
        ),
        ("kilo", ".kilo/kilo.json", "{}"),
    ] {
        let f = folders();
        let file = outside(&f, "file", text);
        link(&file, &f.project.join(at));
        let o = options(&f, true);
        let error = install::configure(platform, &o, false).unwrap_err();
        assert!(
            error.to_string().contains("leads out of the project"),
            "{at}: {error}"
        );
        let messages = install::configure(platform, &o, true).unwrap();
        assert!(
            messages.iter().any(|m| m.contains("left alone")),
            "{at}: {messages:?}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), text, "{at}");
        assert_eq!(fs::read_dir(f.root.join("outside")).unwrap().count(), 1);
    }
}

/// Instructions behind a link out of the repository get no section, and an
/// uninstall takes out the one an earlier version wrote there.
#[test]
fn instructions_that_lead_out_of_the_repository_get_no_section() {
    for (platform, at) in [
        ("claude", "CLAUDE.md"),
        ("codex", "AGENTS.md"),
        ("gemini", "GEMINI.md"),
        ("vscode", ".github/copilot-instructions.md"),
    ] {
        let f = folders();
        let file = f.root.join("profile");
        fs::write(&file, "export A=1\n").unwrap();
        link(&file, &f.project.join(at));
        let o = options(&f, true);
        let error = install::configure(platform, &o, false).unwrap_err();
        assert!(
            error.to_string().contains("leads out of the project"),
            "{at}: {error}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "export A=1\n", "{at}");
        fs::write(&file, "export A=1\n\n## graphicle\n\nold\n").unwrap();
        install::configure(platform, &o, true).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "export A=1\n", "{at}");
        assert!(f.project.join(at).is_symlink(), "{at}");
    }
}

/// A package of a monorepo may link its instructions to the top ones; a link
/// into `.git` is never written through.
#[test]
fn instructions_linked_inside_the_repository_are_written() {
    let f = folders();
    let package = f.project.join("packages/app");
    fs::create_dir_all(&package).unwrap();
    fs::create_dir_all(f.project.join(".git/hooks")).unwrap();
    fs::write(f.project.join("AGENTS.md"), "# Top\n").unwrap();
    link(Path::new("../../AGENTS.md"), &package.join("AGENTS.md"));
    let mut o = options(&f, true);
    o.project_dir = package.clone();
    install::configure("codex", &o, false).unwrap();
    let text = fs::read_to_string(f.project.join("AGENTS.md")).unwrap();
    assert!(
        text.starts_with("# Top\n") && text.contains("## graphicle"),
        "{text}"
    );
    assert!(package.join("AGENTS.md").is_symlink());

    let hook = f.project.join(".git/hooks/post-commit");
    fs::write(&hook, "#!/bin/sh\n").unwrap();
    fs::remove_file(package.join("AGENTS.md")).unwrap();
    link(
        Path::new("../../.git/hooks/post-commit"),
        &package.join("AGENTS.md"),
    );
    assert!(install::configure("codex", &o, false).is_err());
    assert_eq!(fs::read_to_string(&hook).unwrap(), "#!/bin/sh\n");
}

const OLD_PLUGIN: &str =
    "// Graphicle OpenCode plugin\nexport const GraphiclePlugin = async () => ({});\n";

/// On macOS and Linux `//x` is `/x`, so a link spelled as Windows spells
/// another computer is refused by its text alone, before it is followed.
#[test]
fn a_plugin_behind_a_link_to_another_computer_is_not_read() {
    let f = folders();
    let away = f.root.join("away/graphicle.js");
    fs::create_dir_all(away.parent().unwrap()).unwrap();
    fs::write(&away, OLD_PLUGIN).unwrap();
    let remote = PathBuf::from(format!("/{}", away.display()));
    link(&remote, &f.project.join(".opencode/plugins/graphicle.js"));
    let messages =
        install::refresh_opencode_plugins_in(&[f.project.join(".opencode")], &f.home, || true);
    assert!(messages.is_empty(), "{messages:?}");
    assert_eq!(fs::read_to_string(&away).unwrap(), OLD_PLUGIN);
    let o = options(&f, true);
    assert!(install::configure("opencode", &o, false).is_err());
    let g = folders();
    let o = options(&g, true);
    link(&remote, &g.project.join("CLAUDE.md"));
    assert!(install::configure("claude", &o, false).is_err());
    install::configure("claude", &o, true).unwrap();
    assert_eq!(fs::read_to_string(&away).unwrap(), OLD_PLUGIN);
}

/// `hook install` appends to a hook the repository keeps behind a link, and
/// leaves alone one that leads out of it.
#[test]
fn hooks_are_not_written_through_a_link_out_of_the_repository() {
    let f = folders();
    let hooks = f.project.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let profile = f.home.join(".profile");
    fs::write(&profile, "export A=1\n").unwrap();
    link(&profile, &hooks.join("post-commit"));
    let (marker, end) = ("# start", "# end");
    let script = format!("{marker}\ntrue\n{end}\n");
    let install =
        |name: &str| graphicle::hooks::install_hook(&hooks, name, &script, marker, end).unwrap();
    let line = install("post-commit");
    assert!(line.starts_with("left alone:"), "{line}");
    assert_eq!(fs::read_to_string(&profile).unwrap(), "export A=1\n");
    fs::write(&profile, format!("export A=1\n{script}")).unwrap();
    let line = graphicle::hooks::uninstall_hook(&hooks, "post-commit", marker, end).unwrap();
    assert!(line.starts_with("left alone:"), "{line}");
    assert!(fs::read_to_string(&profile).unwrap().contains(marker));

    let kept = f.project.join("scripts/post-merge");
    fs::create_dir_all(kept.parent().unwrap()).unwrap();
    fs::write(&kept, "#!/bin/sh\necho hi\n").unwrap();
    link(
        Path::new("../../scripts/post-merge"),
        &hooks.join("post-merge"),
    );
    let line = install("post-merge");
    assert!(line.starts_with("appended to"), "{line}");
    assert!(fs::read_to_string(&kept).unwrap().contains(marker));
}
