// Adapted from Graphify 0.9.123 (b92d146b), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_export.py
//! Cypher export writes non-string ids and labels as text and null fields
//! as their defaults.
use graphicle::graph::Graph;
use serde_json::json;

#[test]
fn to_cypher_handles_non_string_ids_labels_and_null_fields() {
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false, "graph": {},
            "nodes": [
                {"id": 1, "source_file": "a.py"},
                {"id": "n2", "label": 0, "file_type": null, "source_file": null}
            ],
            "links": [
                {"source": 1, "target": "n2", "relation": null, "confidence": null}
            ]
        }),
        "links",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("non_str.cypher");
    graphicle::export::to_cypher(&g, &out).unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(
        text.contains("MERGE (n:Unknown {id: '1'}) SET n.label = '1'"),
        "{text}"
    );
    assert!(
        text.contains("MERGE (n:Unknown {id: 'n2'}) SET n.label = '0';"),
        "{text}"
    );
    assert!(
        text.contains("MERGE (a)-[:RELATES_TO {confidence: 'EXTRACTED'}]->(b);"),
        "{text}"
    );
}
