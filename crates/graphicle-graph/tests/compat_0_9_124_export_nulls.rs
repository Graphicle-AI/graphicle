// Adapted from Graphify 0.9.124 (2e76c152, 24e1bb0e, f7eaba1d), Apache-2.0;
// see NOTICE.md.
// Upstream: tests/test_report.py, tests/test_export.py
//! Null or odd values in exported graphs: missing or null corpus stats in
//! the report read 0; a canvas edge weight that is null, boolean or not a
//! number is 1.0 and an empty relation or confidence takes the default; a
//! null or empty `_src`/`_tgt` marker leaves the Cypher edge's ends alone.
use graphicle::cluster::Communities;
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn graph(value: Value) -> Graph {
    Graph::from_node_link(&value, "links").unwrap()
}

#[test]
fn report_handles_missing_or_null_corpus_stats() {
    let g = graph(json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [{"id": "a"}, {"id": "b"}],
        "links": [{"source": "a", "target": "b", "relation": "calls",
                   "confidence": "EXTRACTED", "confidence_score": 1.0}]
    }));
    for detection in [json!({}), json!({"total_files": null, "total_words": null})] {
        let out = graphicle::report::generate(
            &g,
            &json!({"communities": {"0": ["a", "b"]}, "cohesion_scores": {"0": 1.0},
                    "community_labels": {"0": "Core"}, "god_node_list": [],
                    "surprise_list": [], "detection_result": detection,
                    "token_cost": {"input": 0, "output": 0}, "root": "./project",
                    "suggested_questions": [], "today": "2026-11-28"}),
        )
        .unwrap();
        assert!(out.contains("- 0 files · ~0 words"), "{out}");
    }
}

/// Upstream also checks a NaN weight and 10**400; neither is representable
/// in a JSON graph, so those two edges are left out here.
#[test]
fn to_canvas_handles_null_and_non_numeric_weights() {
    let ids = ["a", "b", "c", "d", "f", "g"];
    let nodes: Vec<Value> = ids
        .iter()
        .map(|id| json!({"id": id, "label": id, "file_type": "code", "source_file": format!("{id}.py")}))
        .collect();
    let g = graph(json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": nodes,
        "links": [
            {"source": "a", "target": "b", "weight": null, "relation": null, "confidence": null},
            {"source": "b", "target": "c", "weight": "bad", "relation": "calls", "confidence": "EXTRACTED"},
            {"source": "c", "target": "d", "weight": true, "relation": "calls", "confidence": "EXTRACTED"},
            {"source": "f", "target": "g", "weight": "2.5", "relation": "calls", "confidence": "EXTRACTED"}
        ]
    }));
    let communities: Communities = [(0, ids.iter().map(|id| json!(id)).collect())]
        .into_iter()
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.canvas");
    graphicle::export::to_canvas(&g, &communities, &out, &BTreeMap::new(), None, None).unwrap();
    let canvas: Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    let edges = canvas["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 4);
    assert_eq!(edges[0]["fromNode"], "n_f");
    assert_eq!(edges[0]["toNode"], "n_g");
    let null_edge = edges.iter().find(|e| e["fromNode"] == "n_a").unwrap();
    assert_eq!(null_edge["label"], "[EXTRACTED]");
}

#[test]
fn to_cypher_ignores_null_or_empty_src_tgt_and_preserves_zero() {
    let g = graph(json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [{"id": 0, "label": "zero"}, {"id": "a", "label": "alpha"}, {"id": "b", "label": "beta"}],
        "links": [
            {"source": "a", "target": "b", "relation": "calls", "_src": null, "_tgt": null},
            {"source": "b", "target": 0, "relation": "imports", "_src": 0, "_tgt": "b"}
        ]
    }));
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("src_tgt.cypher");
    graphicle::export::to_cypher(&g, &out).unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(!text.contains("MATCH (a {id: ''})"), "{text}");
    assert!(
        text.contains("MATCH (a {id: 'a'}), (b {id: 'b'}) MERGE (a)-[:CALLS"),
        "{text}"
    );
    assert!(
        text.contains("MATCH (a {id: '0'}), (b {id: 'b'}) MERGE (a)-[:IMPORTS"),
        "{text}"
    );
}
