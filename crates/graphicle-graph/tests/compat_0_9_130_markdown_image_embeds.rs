// Adapted from Graphify 0.9.130 (1888c189, #5887), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_markdown_code_spans.py
//! An embedded image (`![alt](src)`) in a Markdown file is recorded as a
//! file citation, and the resolver links the page to every image-type node
//! the semantic or vision pass extracted from that file; an image nothing
//! was extracted from gets no edge.
use graphicle::extractors::markdown::{enter_scan_root, extract_markdown};
use graphicle::markdown_resolution::resolve_markdown_mentions;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

fn guide() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let doc = root.join("docs").join("guide.md");
    fs::create_dir_all(doc.parent().unwrap()).unwrap();
    fs::write(&doc, "# Guide\n\n![a diagram](../assets/diagram.png)\n").unwrap();
    (dir, root, doc)
}

fn page_id(nodes: &[Value]) -> String {
    nodes
        .iter()
        .find(|n| n["node_kind"] == "page")
        .and_then(|n| n["id"].as_str())
        .unwrap()
        .to_string()
}

#[test]
fn extract_markdown_records_an_image_embed_as_a_citation() {
    let (_d, _root, doc) = guide();
    let r = extract_markdown(&doc).unwrap();
    let page = page_id(r["nodes"].as_array().unwrap());
    let citations: Vec<&Value> = r["raw_calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|rc| rc["callee"] == "" && rc["path"].as_str().is_some_and(|p| !p.is_empty()))
        .collect();
    let pairs: Vec<(String, String)> = citations
        .iter()
        .map(|rc| {
            (
                rc["caller_nid"].as_str().unwrap().to_string(),
                rc["path"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(pairs, vec![(page, "../assets/diagram.png".to_string())]);
    assert!(
        citations
            .iter()
            .all(|rc| rc["file_link"] == true && rc["wikilink"] != true)
    );
}

#[test]
fn image_embed_mints_references_to_every_node_the_image_yielded() {
    let (_d, root, doc) = guide();
    let _scan = enter_scan_root(Some(&root));
    let result = extract_markdown(&doc).unwrap();
    let mut all_nodes: Vec<Value> = result["nodes"].as_array().unwrap().clone();
    all_nodes.extend([
        json!({"id": "diagram_components", "label": "Diagram Components", "file_type": "image", "source_file": "assets/diagram.png"}),
        json!({"id": "diagram_dataflow", "label": "Request Dataflow", "file_type": "image", "source_file": "assets/diagram.png"}),
    ]);
    let mut all_edges: Vec<Value> = result["edges"].as_array().unwrap().clone();
    resolve_markdown_mentions(std::slice::from_ref(&result), &all_nodes, &mut all_edges);
    let page = page_id(&all_nodes);
    let refs: BTreeSet<(String, String)> = all_edges
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        refs,
        BTreeSet::from([
            (page.clone(), "diagram_components".to_string()),
            (page, "diagram_dataflow".to_string()),
        ])
    );
}

#[test]
fn image_embed_to_an_unextracted_image_yields_no_edge_or_phantom() {
    let (_d, root, doc) = guide();
    let _scan = enter_scan_root(Some(&root));
    let result = extract_markdown(&doc).unwrap();
    let all_nodes: Vec<Value> = result["nodes"].as_array().unwrap().clone();
    let mut all_edges: Vec<Value> = result["edges"].as_array().unwrap().clone();
    resolve_markdown_mentions(std::slice::from_ref(&result), &all_nodes, &mut all_edges);
    assert!(
        all_edges.iter().all(|e| e["relation"] == "contains"),
        "{all_edges:?}"
    );
}
