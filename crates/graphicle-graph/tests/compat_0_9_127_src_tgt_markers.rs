// Adapted from Graphify 0.9.127 (cc925894, e16d8889), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_analyze.py, tests/test_export.py
//! A null or empty `_src`/`_tgt` marker names no direction: graph_diff,
//! to_canvas and to_html fall back to the edge's own ends, and a marker of
//! `0` is kept.
use graphicle::analyze::graph_diff;
use graphicle::build::Diagnostics;
use graphicle::cluster::Communities;
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn graph(value: Value) -> Graph {
    Graph::from_node_link(&value, "links").unwrap()
}

#[test]
fn graph_diff_ignores_null_or_empty_src_tgt_and_preserves_zero() {
    let nodes = json!([{"id": 0, "label": "zero"}, {"id": "b", "label": "beta"}]);
    let old = graph(json!({
        "directed": false, "multigraph": false, "graph": {}, "nodes": nodes,
        "links": [{"source": 0, "target": "b", "relation": "calls",
                   "confidence": "EXTRACTED", "_src": null, "_tgt": null}]
    }));
    let new = graph(json!({
        "directed": false, "multigraph": false, "graph": {}, "nodes": nodes,
        "links": [{"source": 0, "target": "b", "relation": "calls",
                   "confidence": "EXTRACTED", "_src": 0, "_tgt": "b"}]
    }));
    // Null markers in the old graph must not read as a reversed edge.
    let same = graph_diff(&old, &new).unwrap();
    assert_eq!(same["new_edges"], json!([]));
    assert_eq!(same["removed_edges"], json!([]));

    let empty = graph(json!({
        "directed": false, "multigraph": false, "graph": {}, "nodes": [], "links": []
    }));
    let added = graph(json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [{"id": "a"}, {"id": "b"}, {"id": 0}],
        "links": [
            {"source": "a", "target": "b", "relation": "calls", "confidence": "EXTRACTED",
             "_src": null, "_tgt": ""},
            {"source": "b", "target": 0, "relation": "imports", "confidence": "EXTRACTED",
             "_src": 0, "_tgt": "b"}
        ]
    }));
    let diff = graph_diff(&empty, &added).unwrap();
    let pairs: BTreeSet<String> = diff["new_edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| format!("{}->{}", e["source"], e["target"]))
        .collect();
    assert_eq!(
        pairs,
        BTreeSet::from(["\"a\"->\"b\"".to_string(), "0->\"b\"".to_string()])
    );
}

#[test]
fn to_canvas_and_to_html_ignore_null_or_empty_src_tgt_and_preserve_zero() {
    let g = graph(json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [
            {"id": 0, "label": "Zero", "file_type": "code", "source_file": "z.py"},
            {"id": "a", "label": "Alpha", "file_type": "code", "source_file": "a.py"},
            {"id": "b", "label": "Beta", "file_type": "code", "source_file": "b.py"}
        ],
        "links": [
            {"source": "a", "target": "b", "relation": "calls", "confidence": "EXTRACTED",
             "_src": null, "_tgt": null},
            {"source": "b", "target": 0, "relation": "imports", "confidence": "EXTRACTED",
             "_src": 0, "_tgt": "b"}
        ]
    }));
    let communities: Communities = [(0, vec![json!(0), json!("a"), json!("b")])]
        .into_iter()
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let canvas_out = dir.path().join("out.canvas");
    graphicle::export::to_canvas(&g, &communities, &canvas_out, &BTreeMap::new(), None, None)
        .unwrap();
    let canvas: Value =
        serde_json::from_str(&std::fs::read_to_string(&canvas_out).unwrap()).unwrap();
    let edge_pairs: BTreeSet<(String, String)> = canvas["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["fromNode"].as_str().unwrap().to_string(),
                e["toNode"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert!(
        edge_pairs.contains(&("n_a".into(), "n_b".into())),
        "{edge_pairs:?}"
    );
    assert!(
        edge_pairs.contains(&("n_0".into(), "n_b".into())),
        "{edge_pairs:?}"
    );

    let html_out = dir.path().join("out.html");
    let mut d = Diagnostics::default();
    graphicle::exporters::html::to_html(
        &g,
        &communities,
        &html_out,
        &graphicle::exporters::html::HtmlOptions::default(),
        &mut d,
    )
    .unwrap();
    // Upstream matches `"from": "a"`; compare without the space after the
    // colon, whichever spacing the page's JSON uses.
    let html = std::fs::read_to_string(&html_out)
        .unwrap()
        .replace("\": ", "\":");
    assert!(!html.contains("\"from\":null"));
    assert!(!html.contains("\"to\":null"));
    assert!(html.contains("\"from\":\"a\"") && html.contains("\"to\":\"b\""));
    assert!(html.contains("\"from\":0"));
}
