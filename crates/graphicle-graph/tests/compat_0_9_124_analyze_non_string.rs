// Adapted from Graphify 0.9.124 (1014fe9a), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_analyze.py
//! The file-hub and JSON-key checks read a non-string label or source file
//! as neither, instead of failing.
use graphicle::analyze::{god_nodes, is_file_node, is_json_key_node};
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};

fn attrs(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn file_and_json_key_node_checks_handle_non_string_attrs() {
    let mut g = Graph::new(false, false);
    for (id, a) in [
        ("n1", json!({"label": 123, "source_file": "a.py"})),
        ("n2", json!({"label": "name", "source_file": 456})),
        ("n3", json!({"label": 789, "source_file": "config.json"})),
    ] {
        g.add_node(json!(id), attrs(a)).unwrap();
    }
    for target in ["n2", "n3"] {
        g.add_edge(
            json!("n1"),
            json!(target),
            None,
            attrs(json!({"relation": "calls"})),
        )
        .unwrap();
    }
    let index = |id: &str| g.node_index(&json!(id)).unwrap();
    assert!(!is_file_node(&g, index("n1")).unwrap());
    assert!(!is_file_node(&g, index("n2")).unwrap());
    assert!(!is_json_key_node(&g, index("n2")).unwrap());
    assert!(!is_json_key_node(&g, index("n3")).unwrap());
    let ids: Vec<Value> = god_nodes(&g, 5, None)
        .unwrap()
        .into_iter()
        .map(|n| n["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!("n1"), json!("n3")]);
}
