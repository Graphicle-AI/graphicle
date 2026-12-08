// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_analyze.py
//! graph_diff on mixed int and string node ids, and on parallel edges of
//! one relation (Graphify 0.9.121, d4b849df).
use graphicle::analyze::graph_diff;
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

fn attrs(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn graph_diff_handles_mixed_int_and_str_node_ids() {
    let mut old = Graph::new(false, false);
    old.add_node(json!(1), attrs(json!({"label": "One"})))
        .unwrap();
    old.add_node(json!("1"), attrs(json!({"label": "StrOne"})))
        .unwrap();
    old.add_node(json!("target"), attrs(json!({"label": "Target"})))
        .unwrap();
    old.add_edge(
        json!(1),
        json!("target"),
        None,
        attrs(json!({"relation": "calls", "confidence": "EXTRACTED"})),
    )
    .unwrap();
    let mut new = old.clone();
    new.add_edge(
        json!("1"),
        json!("target"),
        None,
        attrs(json!({"relation": "uses", "confidence": "INFERRED"})),
    )
    .unwrap();
    let diff = graph_diff(&old, &new).unwrap();
    assert_eq!(diff["removed_edges"], json!([]));
    assert_eq!(diff["new_edges"].as_array().unwrap().len(), 1);
    assert_eq!(diff["new_edges"][0]["relation"], "uses");
    assert_eq!(diff["summary"], "1 new edge");
}

#[test]
fn graph_diff_preserves_multigraph_parallel_edges_same_relation() {
    let mut old = Graph::new(false, true);
    old.add_node(json!("a"), attrs(json!({"label": "A"})))
        .unwrap();
    old.add_node(json!("b"), attrs(json!({"label": "B"})))
        .unwrap();
    let mut new = old.clone();
    for confidence in ["EXTRACTED", "INFERRED"] {
        new.add_edge(
            json!("a"),
            json!("b"),
            None,
            attrs(json!({"relation": "calls", "confidence": confidence})),
        )
        .unwrap();
    }
    let diff = graph_diff(&old, &new).unwrap();
    let edges = diff["new_edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(
        edges
            .iter()
            .map(|e| e["confidence"].as_str().unwrap())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["EXTRACTED", "INFERRED"])
    );
}
