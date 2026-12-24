//! Every command brings an OpenCode plugin of an older release up to date
//! before it runs, in the working folder too, which is any repository.
#![cfg(unix)]
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const OLD_PLUGIN: &str =
    "// Graphicle OpenCode plugin\nexport const GraphiclePlugin = async () => ({});\n";

struct Folders {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    project: PathBuf,
}
fn folders() -> Folders {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (home, project) = (root.join("home"), root.join("project"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();
    Folders {
        _dir: dir,
        root,
        home,
        project,
    }
}
fn link(target: &Path, at: &Path) {
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    symlink(target, at).unwrap();
}
fn program(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{text}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
/// `graphicle-graph query` in the project, with `path` as `PATH`.
fn query(f: &Folders, path: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_graphicle-graph"))
        .args(["query", "anything"])
        .current_dir(&f.project)
        .env("HOME", &f.home)
        .env("PATH", path)
        .env_remove("GRAPHICLE_NO_AUTO_REFRESH")
        .output()
        .unwrap();
    assert!(output.status.code().is_some(), "{output:?}");
}

/// Every command brings an old OpenCode plugin of the working folder up to
/// date: not through a link out of the repository, and never by a program
/// that a relative `PATH` entry finds in the working folder.
#[test]
fn the_refresh_of_old_plugins_stays_in_the_working_folder() {
    let f = folders();
    let bin = f.root.join("bin");
    program(&bin.join("opencode"), "echo 2.3.0");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let away = f.root.join("away");
    fs::create_dir_all(&away).unwrap();
    fs::write(away.join("graphicle.js"), OLD_PLUGIN).unwrap();
    link(&away, &f.project.join(".opencode/plugins"));
    query(&f, &path);
    assert_eq!(
        fs::read_to_string(away.join("graphicle.js")).unwrap(),
        OLD_PLUGIN
    );

    let g = folders();
    let plugin = g.project.join(".opencode/plugins/graphicle.js");
    fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    fs::write(&plugin, OLD_PLUGIN).unwrap();
    let marker = g.root.join("ran");
    program(
        &g.project.join("opencode"),
        &format!("touch '{}'; echo 2.3.0", marker.display()),
    );
    query(&g, ".:/usr/bin:/bin");
    assert!(!marker.exists(), "a program of the working folder ran");
    // The one on PATH decides, and a plain old plugin is brought up to date.
    program(&bin.join("opencode"), "echo 2.3.0");
    query(&g, &path);
    assert_ne!(fs::read_to_string(&plugin).unwrap(), OLD_PLUGIN);
}
