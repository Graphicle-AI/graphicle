// Adapted from Graphify 0.9.106, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_incremental_type_resolution.py
//! Incremental rebuilds keep the unchanged files' C++ alias, base and
//! include facts (Graphify 0.9.106, 6edd017f).
use graphicle::watch::{self, RebuildOptions};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn corpus(root: &Path) -> PathBuf {
    fs::write(root.join("worker.hpp"), "struct Worker { void Work(); };").unwrap();
    fs::write(
        root.join("types.hpp"),
        "#include \"worker.hpp\"\nstruct Base { using Alias = Worker; Alias actions; }; struct Derived : Base {};",
    )
    .unwrap();
    let caller = root.join("use.cpp");
    fs::write(
        &caller,
        "#include \"types.hpp\"\nvoid Run(Derived& x) { x.actions.Work(); }",
    )
    .unwrap();
    caller
}

fn assert_call(root: &Path) {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect::<BTreeMap<_, _>>();
    let links = graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap();
    let calls = links
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                nodes[e["source"].as_str().unwrap()]["label"].clone(),
                nodes[e["target"].as_str().unwrap()]["label"].clone(),
                e["confidence"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert!(
        links.iter().any(|e| {
            e["relation"] == "calls"
                && nodes[e["source"].as_str().unwrap()]["label"] == "Run()"
                && nodes[e["target"].as_str().unwrap()]["label"] == ".Work()"
                && e["confidence"] == "INFERRED"
        }),
        "calls: {calls:?}"
    );
}

fn change(caller: &Path) {
    let text = fs::read_to_string(caller).unwrap();
    fs::write(caller, format!("{text}\n// changed caller\n")).unwrap();
}

#[test]
fn watcher_rebuild_retains_unchanged_cpp_type_facts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let caller = corpus(&root);
    let rebuild = |incremental: bool| {
        let result = watch::rebuild(
            &root,
            &RebuildOptions {
                incremental,
                acquire_lock: false,
                no_cluster: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(result.success);
    };
    rebuild(false);
    assert_call(&root);
    change(&caller);
    rebuild(true);
    assert_call(&root);
}

#[test]
fn cli_extract_retains_unchanged_cpp_type_facts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let caller = corpus(&root);
    let run = || {
        let out = graphicle::cli::run(
            &["extract", root.to_str().unwrap(), "--code-only"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
        );
        assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    };
    run();
    assert_call(&root);
    change(&caller);
    run();
    assert_call(&root);
}
