// Adapted from Graphify 0.9.124 (5c8bfeeb), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_semantic_unattributed_edges.py
//! A semantic edge without a source file is cached with the one file both
//! its endpoints belong to; an edge across files, to an endpoint of
//! conflicting provenance or to an unknown node is not cached.
use graphicle::cache::{ExtractionCache, SemanticOptions};
use serde_json::{Value, json};
use std::fs;

#[test]
fn unattributed_edge_round_trips_with_a_single_owner() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let first = root.join("a.md");
    let second = root.join("b.md");
    fs::write(&first, "# A\n").unwrap();
    fs::write(&second, "# B\n").unwrap();
    let first_s = first.to_string_lossy().to_string();
    let second_s = second.to_string_lossy().to_string();
    let nodes: Vec<Value> = [
        ("one", first_s.as_str()),
        ("two", "a.md"),
        ("other", "b.md"),
        ("shared", "a.md"),
        ("shared", "b.md"),
    ]
    .iter()
    .map(|(id, sf)| json!({"id": id, "label": id, "source_file": sf}))
    .collect();
    let edges: Vec<Value> = ["two", "other", "shared", "missing"]
        .iter()
        .map(|t| {
            json!({"source": "one", "target": t, "relation": "references",
                   "confidence": "EXTRACTED"})
        })
        .collect();
    let options = SemanticOptions {
        root: root.clone(),
        cache_root: None,
        mode: None,
        prompt: None,
        prompt_file: None,
        merge_existing: false,
        allowed_source_files: Some(vec![first_s.clone(), second_s.clone()]),
        partial_source_files: None,
    };
    let saved = ExtractionCache::default()
        .save_semantic(&nodes, &edges, &[], &options)
        .unwrap();
    assert_eq!(saved, 2);
    let checked = ExtractionCache::default()
        .check_semantic(&[first_s.clone(), second_s.clone()], &options)
        .unwrap();
    assert_eq!(checked[3], json!([]), "{checked}");
    let replayed: Vec<(String, String, String)> = checked[1]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["source_file"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        replayed,
        vec![("one".to_string(), "two".to_string(), first_s.clone())]
    );
    assert!(edges.iter().all(|e| e.get("source_file").is_none()));
}
