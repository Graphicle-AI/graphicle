//! Folders the user made a link of: a capture is written through one on this
//! computer, and a vault whose `.obsidian` is a link is written without it.
#![cfg(unix)]
use graphicle::{build::Diagnostics, cluster, export, graph::Graph, ingest};
use serde_json::json;
use std::{fs, os::unix::fs::symlink, path::PathBuf};

#[test]
fn an_answer_is_saved_through_a_linked_folder_of_this_computer() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let real = base.join("notes");
    fs::create_dir(&real).unwrap();
    let linked = base.join("memory");
    symlink(&real, &linked).unwrap();
    let save =
        |folder: PathBuf| ingest::save_query_result("Why?", "So.", &folder, &Default::default());
    for folder in [linked.clone(), linked.join("below")] {
        let file = save(folder).unwrap();
        assert!(fs::read_to_string(file).unwrap().contains("So."));
    }
    assert_eq!(fs::read_dir(&real).unwrap().count(), 2);
    // `//x` names another machine, and is the local `/x` here.
    let away = base.join("away");
    symlink(format!("/{}", real.display()), &away).unwrap();
    let error = save(away).unwrap_err().to_string();
    assert!(error.contains("remote"), "{error}");
}

#[test]
fn a_vault_with_linked_settings_is_written_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let (vault, settings) = (base.join("vault"), base.join("settings"));
    fs::create_dir(&vault).unwrap();
    fs::create_dir(&settings).unwrap();
    symlink(&settings, vault.join(".obsidian")).unwrap();
    let mut graph = Graph::new(false, false);
    let node = json!({"label": "alpha", "source_file": "a.py"});
    graph
        .add_node(json!("a"), node.as_object().unwrap().clone())
        .unwrap();
    let communities: cluster::Communities = vec![(0, vec![json!("a")])];
    let mut diagnostics = Diagnostics::default();
    export::to_obsidian(
        &graph,
        &communities,
        &vault,
        &export::VaultOptions::default(),
        &mut diagnostics,
    )
    .unwrap();
    assert!(vault.join("alpha.md").is_file());
    assert_eq!(fs::read_dir(&settings).unwrap().count(), 0);
}
