//! A file that is asked for beside the scanned ones, and that the scan lists
//! nowhere, is not read through a link to another machine. On Unix a path
//! that begins with `//` stands for another machine: it is the local path
//! without the first slash, so a look through the link would find the file.
#![cfg(unix)]
use std::{fs, os::unix::fs::symlink, path::Path};

/// What `ask` finds with `name` in the project a link to `target`, spelled as
/// on another machine and as on this one.
fn linked(root: &Path, name: &str, target: &Path, ask: &dyn Fn() -> bool) -> [bool; 2] {
    let link = root.join(name);
    [
        format!("/{}", target.display()),
        target.display().to_string(),
    ]
    .map(|spelled| {
        symlink(spelled, &link).unwrap();
        graphicle::path_guard::forget_link_checks();
        graphicle::extractors::rst::forget_sphinx_folders();
        let found = ask();
        fs::remove_file(&link).unwrap();
        found
    })
}

#[test]
fn a_go_module_file_behind_a_link_to_another_machine_names_no_module() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    // Not above the project, where it would be looked for as well.
    let (root, target) = (base.join("repo"), base.join("other/go.mod"));
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir(base.join("other")).unwrap();
    fs::write(&target, "module example.com/x\n").unwrap();
    let module = || {
        graphicle::extractors::resolution_types::go_import_path_for_file(
            &root.join("lib/a.go"),
            &root,
        )
        .is_some()
    };
    assert_eq!(linked(&root, "go.mod", &target, &module), [false, true]);
}

#[test]
fn a_sphinx_configuration_behind_a_link_to_another_machine_is_not_read() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (root, target) = (base.join("repo"), base.join("settings.py"));
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(&target, "source_suffix = ['.rst', '.txt']\n").unwrap();
    let page = || graphicle::extractors::rst::is_sphinx_txt(&root.join("docs/a.txt"));
    assert_eq!(linked(&root, "conf.py", &target, &page), [false, true]);
    // Nor is one that is no file, or that has no end.
    symlink("/dev/zero", root.join("conf.py")).unwrap();
    graphicle::extractors::rst::forget_sphinx_folders();
    assert!(!page());
}
