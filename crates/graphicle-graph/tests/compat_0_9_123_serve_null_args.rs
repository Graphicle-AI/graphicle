// Adapted from Graphify 0.9.123 (370dc1b0), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_serve.py
//! Null tool arguments take their defaults; bounds are clamped.
use serde_json::{Value, json};

fn path(arguments: Value) -> String {
    graphicle::dispatch(&json!({
        "operation": "serve",
        "action": "shortest_path_text",
        "graph": {
            "directed": true, "multigraph": false, "graph": {},
            "nodes": [
                {"id": "extract", "label": "extract", "source_file": "a.py"},
                {"id": "build", "label": "build", "source_file": "b.py"}
            ],
            "links": [
                {"source": "extract", "target": "build", "relation": "calls", "confidence": "EXTRACTED"}
            ]
        },
        "arguments": arguments,
    }))
    .unwrap()
    .as_str()
    .unwrap()
    .to_string()
}

#[test]
fn shortest_path_handles_null_arguments() {
    let out =
        path(json!({"source": "extract", "target": "build", "max_hops": null, "undirected": null}));
    assert!(out.contains("extract") && out.contains("build"), "{out}");
    assert!(!out.contains("exceeds"), "{out}");
    // max_hops below 1 is raised to 1.
    let out = path(json!({"source": "extract", "target": "build", "max_hops": 0}));
    assert!(!out.contains("exceeds"), "{out}");
}
