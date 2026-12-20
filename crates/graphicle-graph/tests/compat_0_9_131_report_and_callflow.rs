// Adapted from Graphify 0.9.131 (7d44d4e6, #6010; d76d822e, #6096),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_analyze.py, tests/test_callflow_html.py
//! A bridge-node question names the neighbouring communities sorted and
//! leaves out unclustered neighbours; the call-flow page raises Mermaid's
//! text size limit in both the init directive and the client script.
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};
use std::fs;

#[test]
fn suggest_questions_bridge_ignores_unclustered_neighbors_and_is_deterministic() {
    let node = |id: &str| json!({"id": id, "label": id, "source_file": "src/example.py", "file_type": "code"});
    let edge = |s: &str, t: &str| json!({"source": s, "target": t, "relation": "calls"});
    let nodes: Vec<Value> = ["a", "b", "c", "d", "e", "f", "u"].map(node).to_vec();
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false, "graph": {},
            "nodes": nodes,
            "links": [edge("a", "b"), edge("b", "c"), edge("c", "d"), edge("b", "e"), edge("e", "f"), edge("b", "u")],
        }),
        "links",
    )
    .unwrap();
    let communities: Vec<(i64, Vec<Value>)> = vec![
        (0, vec![json!("a"), json!("b")]),
        (2, vec![json!("e"), json!("f")]),
        (1, vec![json!("c"), json!("d")]),
    ];
    let mut labels = Map::new();
    labels.insert("0".into(), json!("Core"));
    labels.insert("1".into(), json!("Leaf"));
    labels.insert("2".into(), json!("Auth"));
    let questions = graphicle::analyze::suggest_questions(&g, &communities, &labels, 10).unwrap();
    let bridge = questions
        .iter()
        .find(|q| {
            q["type"] == "bridge_node" && q["question"].as_str().is_some_and(|t| t.contains("`b`"))
        })
        .unwrap_or_else(|| panic!("{questions:?}"));
    let text = bridge["question"].as_str().unwrap();
    assert!(!text.contains("Community None"), "{text}");
    assert_eq!(text, "Why does `b` connect `Core` to `Leaf`, `Auth`?");
}

#[test]
fn callflow_html_sets_mermaid_max_text_size() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let out = base.join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let graph = json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [
            {"id": "api", "label": "ApiClient", "source_file": "src/api.py", "file_type": "code", "community": 0},
            {"id": "run", "label": "run()", "source_file": "src/main.py", "file_type": "code", "community": 0},
        ],
        "links": [{"source": "run", "target": "api", "relation": "calls", "confidence": "EXTRACTED"}],
    });
    fs::write(out.join("graph.json"), graph.to_string()).unwrap();
    let options = graphicle::callflow_html::CallflowOptions {
        project: Some(base.to_string_lossy().into_owned()),
        output: Some(base.join("callflow.html").to_string_lossy().into_owned()),
        max_sections: 2,
        ..Default::default()
    };
    let written =
        graphicle::callflow_html::write_callflow_html(&options, Some("2026-12-18")).unwrap();
    let html = fs::read_to_string(written.path).unwrap();
    assert!(html.contains("maxTextSize: 250000"), "client script");
    assert!(
        html.contains("\"maxTextSize\": 250000") || html.contains("\"maxTextSize\":250000"),
        "init directive"
    );
}
