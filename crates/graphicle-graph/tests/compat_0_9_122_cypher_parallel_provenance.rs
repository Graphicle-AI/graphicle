// Adapted from Graphify 0.9.122, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cypher_parallel_provenance.py
//! Cypher export keeps each parallel call site of a multigraph, with its
//! provenance (Graphify 0.9.122, d01ffe9b).
use graphicle::export::to_cypher;
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

fn attrs(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

#[test]
fn cypher_exports_distinct_call_sites_with_provenance() {
    let mut graph = Graph::new(false, true);
    graph
        .add_node(
            json!("caller"),
            attrs(json!({"label": "Caller", "source_file": "src/a.py", "source_location": "L10"})),
        )
        .unwrap();
    graph
        .add_node(
            json!("callee"),
            attrs(json!({"label": "Callee", "source_file": "src/b.py", "source_location": "L20"})),
        )
        .unwrap();
    for location in ["L42", "L77", "L77"] {
        graph
            .add_edge(
                json!("callee"),
                json!("caller"),
                None,
                attrs(
                    json!({"_src": "caller", "_tgt": "callee", "relation": "calls",
                             "confidence": "EXTRACTED", "source_file": "src/a.py",
                             "source_location": location, "context": "call"}),
                ),
            )
            .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("graph.cypher");
    to_cypher(&graph, &output).unwrap();
    let before = std::fs::read_to_string(&output).unwrap();
    let statements = before
        .lines()
        .filter(|line| line.starts_with("MATCH (a"))
        .collect::<Vec<_>>();
    assert_eq!(statements.len(), 3, "{before}");
    assert_eq!(
        statements
            .iter()
            .map(|line| line.split(" SET ").next().unwrap())
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
    assert!(
        statements
            .iter()
            .all(|line| line.contains("MATCH (a {id: 'caller'}), (b {id: 'callee'})"))
    );
    assert!(
        statements
            .iter()
            .all(|line| line.contains("source_file = 'src/a.py'")
                && line.contains("context = 'call'"))
    );
    assert!(statements[0].contains("'L42'"));
    assert!(statements[1..].iter().all(|line| line.contains("'L77'")));
    assert!(before.contains("n.source_file = 'src/b.py'"));
    assert!(before.contains("n.source_location = 'L20'"));
    to_cypher(&graph, &output).unwrap();
    assert_eq!(std::fs::read_to_string(&output).unwrap(), before);
}
