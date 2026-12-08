// Adapted from Graphify 0.9.128 (8cb8b5c1), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_go_type_refs_go_definitions.py
//! A Go import resolves only against Go declarations: a `.mockery.yaml` key
//! beside a Go type must not make the type ambiguous.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

#[test]
fn imported_type_ignores_same_named_non_go_key() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("go.mod"), "module example.com/repro\n\ngo 1.22\n").unwrap();
    let pod = root.join("pod");
    fs::create_dir_all(&pod).unwrap();
    fs::write(
        pod.join("manager.go"),
        "package pod\n\ntype Manager interface{ Run() }\n",
    )
    .unwrap();
    fs::write(
        pod.join(".mockery.yaml"),
        "packages:\n  example.com/repro/pod:\n    interfaces:\n      Manager: {}\n",
    )
    .unwrap();
    fs::write(
        root.join("app.go"),
        "package repro\n\nimport \"example.com/repro/pod\"\n\ntype App struct{ pods pod.Manager }\n",
    )
    .unwrap();
    let mut paths = vec![
        root.join("app.go"),
        pod.join("manager.go"),
        pod.join(".mockery.yaml"),
    ];
    paths.sort();
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        parallel: false,
        ..Default::default()
    };
    let result = extract(&paths, &options).unwrap();
    let by_id = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap_or("").to_string(), n.clone()))
        .collect::<BTreeMap<String, Value>>();
    let app_ids = by_id
        .iter()
        .filter(|(_, n)| n["label"] == "App")
        .map(|(id, _)| id.clone())
        .collect::<BTreeSet<_>>();
    let targets = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "references"
                && app_ids.contains(e["source"].as_str().unwrap_or(""))
        })
        .map(|e| e["target"].as_str().unwrap_or("").to_string())
        .collect::<BTreeSet<_>>();
    assert!(
        targets.iter().any(|t| by_id
            .get(t)
            .and_then(|n| n["source_file"].as_str())
            .is_some_and(|sf| sf.ends_with("pod/manager.go"))),
        "{targets:?}"
    );
}
