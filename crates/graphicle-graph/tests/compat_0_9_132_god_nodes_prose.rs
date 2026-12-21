// Adapted from Graphify 0.9.132 (561cac95, #6184), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_god_nodes_prose_exclusion.py
//! god_nodes ranks code abstractions: document, paper and image nodes do
//! not compete, however many backlinks a document title collects.
use graphicle::graph::Graph;
use serde_json::{Value, json};

fn graph() -> Graph {
    let mut nodes = vec![
        json!({"id": "doc_title", "label": "Registro de cambios - Proyecto", "file_type": "document", "source_file": "docs/REGISTRO.md"}),
        json!({"id": "manga", "label": "Manga", "file_type": "code", "source_file": "domain/Manga.kt"}),
        json!({"id": "source", "label": "Source", "file_type": "code", "source_file": "domain/Source.kt"}),
    ];
    let mut links = vec![];
    // The document title is the most connected node in the graph.
    for i in 0..6 {
        nodes.push(json!({"id": format!("mention_{i}"), "label": format!("mention_{i}"), "file_type": "code", "source_file": format!("src/m{i}.kt")}));
        links.push(json!({"source": "doc_title", "target": format!("mention_{i}")}));
    }
    links.push(json!({"source": "manga", "target": "source"}));
    links.push(json!({"source": "manga", "target": "mention_0"}));
    links.push(json!({"source": "source", "target": "mention_1"}));
    Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {}, "nodes": nodes, "links": links}),
        "links",
    )
    .unwrap()
}

fn labels(result: &[Value]) -> Vec<String> {
    result
        .iter()
        .map(|r| r["label"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn document_node_is_not_a_god_node() {
    let result = labels(&graphicle::analyze::god_nodes(&graph(), 10, None).unwrap());
    assert!(
        !result.contains(&"Registro de cambios - Proyecto".to_string()),
        "{result:?}"
    );
    assert!(result.contains(&"Manga".to_string()), "{result:?}");
    assert!(result.contains(&"Source".to_string()), "{result:?}");
}

#[test]
fn code_ranking_is_unchanged() {
    let result = labels(&graphicle::analyze::god_nodes(&graph(), 2, None).unwrap());
    assert_eq!(result, ["Manga", "Source"]);
}
