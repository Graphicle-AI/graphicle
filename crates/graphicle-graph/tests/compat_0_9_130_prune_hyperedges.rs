// Adapted from Graphify 0.9.130 (b6c746ee, #5961), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_compact_graph_json.py
//! Pruning an excluded file's nodes from graph.json scrubs the hyperedges
//! too: those the file owns, members whose nodes were removed (legacy
//! `members` / `node_ids` keys alike), malformed members, and hyperedges
//! left with no member; both the top-level list and `graph.hyperedges`.
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn graph_file(path: &Path, ids: &[&str]) -> Value {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": ids.iter().map(|id| json!({"id": id, "label": id})).collect::<Vec<_>>(),
        "links": [],
    })
}

fn prune(graph: &Path, stale: &[&str]) -> i64 {
    graphicle::cli::dispatch(&json!({"action": "prune", "graph": graph, "stale": stale}))
        .unwrap()
        .as_i64()
        .unwrap()
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn keep_and_drop(graph: &Path) -> Value {
    let mut data = graph_file(graph, &["keep", "drop"]);
    data["nodes"][0]["source_file"] = json!("keep.py");
    data["nodes"][1]["source_file"] = json!("gone.py");
    data
}

#[test]
fn prune_filters_nested_hyperedges() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.json");
    let mut data = keep_and_drop(&graph);
    let hyper = json!([
        {"id": "owned_by_gone", "label": "x", "nodes": ["keep"], "source_file": "gone.py"},
        {"id": "owned_by_keep", "label": "k", "nodes": ["drop", "keep"], "source_file": "keep.py"},
    ]);
    data["hyperedges"] = hyper.clone();
    data["graph"]["hyperedges"] = hyper;
    fs::write(&graph, data.to_string()).unwrap();
    assert_eq!(prune(&graph, &["gone.py"]), 1);
    let pruned = read(&graph);
    for slot in [&pruned["hyperedges"], &pruned["graph"]["hyperedges"]] {
        let ids: Vec<&str> = slot
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["owned_by_keep"]);
        assert_eq!(slot[0]["nodes"], json!(["keep"]));
    }
}

#[test]
fn prune_drops_hyperedge_when_no_member_survives() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.json");
    let mut data = keep_and_drop(&graph);
    data["hyperedges"] =
        json!([{"id": "empty_after", "label": "e", "nodes": ["drop"], "source_file": "keep.py"}]);
    fs::write(&graph, data.to_string()).unwrap();
    assert_eq!(prune(&graph, &["gone.py"]), 1);
    assert_eq!(read(&graph)["hyperedges"], json!([]));
}

#[test]
fn prune_tolerates_malformed_hyperedge_member() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.json");
    let mut data = keep_and_drop(&graph);
    data["hyperedges"] = json!([{"id": "kept", "label": "k", "nodes": [["malformed"], "drop", "keep"], "source_file": "keep.py"}]);
    fs::write(&graph, data.to_string()).unwrap();
    assert_eq!(prune(&graph, &["gone.py"]), 1);
    assert_eq!(read(&graph)["hyperedges"][0]["nodes"], json!(["keep"]));
}

#[test]
fn prune_writes_nested_only_change() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join("graph.json");
    let mut data = graph_file(&graph, &["keep"]);
    data["nodes"][0]["source_file"] = json!("keep.py");
    data["graph"]["hyperedges"] =
        json!([{"id": "stale", "label": "s", "nodes": ["keep"], "source_file": "gone.py"}]);
    fs::write(&graph, data.to_string()).unwrap();
    assert_eq!(prune(&graph, &["gone.py"]), 0);
    assert_eq!(read(&graph)["graph"]["hyperedges"], json!([]));
}

#[test]
fn prune_filters_legacy_hyperedge_member_fields() {
    let dir = tempfile::tempdir().unwrap();
    for field in ["members", "node_ids"] {
        let graph = dir.path().join(format!("graph_{field}.json"));
        let mut data = keep_and_drop(&graph);
        data["hyperedges"] = json!([
            {"id": "legacy", "label": "l", field: ["drop", "keep"], "source_file": "keep.py"},
            {"id": "legacy_empty", "label": "e", field: ["drop"], "source_file": "keep.py"},
        ]);
        fs::write(&graph, data.to_string()).unwrap();
        assert_eq!(prune(&graph, &["gone.py"]), 1, "{field}");
        let pruned = read(&graph);
        let ids: Vec<&str> = pruned["hyperedges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["legacy"], "{field}");
        assert_eq!(pruned["hyperedges"][0][field], json!(["keep"]), "{field}");
    }
}
