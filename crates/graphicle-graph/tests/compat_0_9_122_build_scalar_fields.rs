// Adapted from Graphify 0.9.122 (d94f0ed4), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_build_scalar_fields.py
//! Malformed extraction field types (#5539): bad records are skipped or
//! repaired before dedup and assembly, and validation names each field.
use graphicle::build::{BuildOptions, Diagnostics, build, build_from_json};
use graphicle::graph::Graph;
use graphicle::validate::validate_extraction;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn data() -> Value {
    json!({
        "nodes": [
            {"id": "a", "label": 123, "file_type": "code", "source_file": 42},
            {"id": 2, "label": "Target", "file_type": "code", "source_file": "b.py"},
            {"id": null, "label": "Bad", "file_type": "code", "source_file": "a.py"},
            {"id": true, "label": "Also bad", "file_type": "code", "source_file": "a.py"},
        ],
        "edges": [
            {"source": "a", "target": 2, "relation": "calls",
             "confidence": "EXTRACTED", "source_file": 42},
            {"source": "a", "target": 2, "relation": ["calls"],
             "confidence": "EXTRACTED", "source_file": "a.py"},
            {"source": true, "target": 2, "relation": "calls",
             "confidence": "EXTRACTED", "source_file": "a.py"},
        ],
    })
}

fn check(graph: &Graph) {
    let link = graph.to_node_link("links");
    let ids: BTreeSet<&str> = link["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str())
        .collect();
    assert_eq!(ids, ["a", "2"].into_iter().collect());
    let a = link["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "a")
        .unwrap();
    assert_eq!(a["label"], "a");
    assert_eq!(a["source_file"], "");
    let links = link["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0]["relation"], "calls");
    assert_eq!(links[0]["source_file"], "b.py");
}

#[test]
fn malformed_extraction_fields_are_reported_by_validation() {
    let errors = validate_extraction(&data()).unwrap();
    for field in ["id", "label", "source_file", "relation", "source", "target"] {
        assert!(
            errors
                .iter()
                .any(|e| e.contains(field) && e.contains("must be a string")),
            "{field}: {errors:?}"
        );
    }
}

#[test]
fn malformed_extraction_fields_do_not_break_good_records_build_from_json() {
    let mut messages = Diagnostics::default();
    let graph = build_from_json(&mut data(), false, None, &mut messages).unwrap();
    check(&graph);
    assert!(
        messages
            .stderr
            .iter()
            .any(|m| m.contains("malformed field types")),
        "{:?}",
        messages.stderr
    );
}

#[test]
fn malformed_extraction_fields_do_not_break_good_records_build() {
    let mut messages = Diagnostics::default();
    let graph = build(&[data()], &BuildOptions::default(), &mut messages, None).unwrap();
    check(&graph);
}
