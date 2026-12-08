// Adapted from Graphify 0.9.122 (b4f1242a), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_serve.py
//! Shortest path over a graph whose node ids mix integers and strings.
use serde_json::{Value, json};

fn path(graph: &Value, arguments: Value) -> String {
    graphicle::dispatch(&json!({
        "operation": "serve",
        "action": "shortest_path_text",
        "graph": graph,
        "arguments": arguments,
    }))
    .unwrap()
    .as_str()
    .unwrap()
    .to_string()
}

#[test]
fn shortest_path_handles_mixed_int_and_str_node_ids() {
    let graph = json!({
        "directed": true, "multigraph": false, "graph": {},
        "nodes": [
            {"id": 1, "label": "alpha", "source_file": "a.py"},
            {"id": "n2", "label": "beta", "source_file": "b.py"},
            {"id": 3, "label": "gamma", "source_file": "c.py"},
        ],
        "links": [
            {"source": 1, "target": "n2", "relation": "calls", "confidence": "EXTRACTED"},
            {"source": "n2", "target": 3, "relation": "contains", "confidence": "EXTRACTED"},
        ],
    });
    let out = path(&graph, json!({"source": "alpha", "target": "gamma"}));
    assert!(out.contains("alpha") && out.contains("gamma"), "{out}");
    // The reverse `contains` hop also works in directed mode: gamma -> n2.
    let out = path(&graph, json!({"source": "gamma", "target": "beta"}));
    assert!(out.contains("gamma") && out.contains("beta"), "{out}");
    let out = path(
        &graph,
        json!({"source": "gamma", "target": "alpha", "undirected": true}),
    );
    assert!(out.contains("gamma") && out.contains("alpha"), "{out}");
}
