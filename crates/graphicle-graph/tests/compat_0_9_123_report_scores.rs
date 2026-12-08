// Adapted from Graphify 0.9.123 (8820ef8a, c4c145c8), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_report.py
//! The report reads a confidence_score only when it is a finite number
//! (not a bool); otherwise an INFERRED edge counts 0.5 and a tag shows no
//! score. A non-INFERRED surprise never shows a score.
use graphicle::graph::Graph;
use serde_json::json;

#[test]
fn report_handles_null_and_non_numeric_confidence_scores() {
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false,
            "graph": {"hyperedges": [
                {"id": "h1", "label": "Group", "nodes": ["a"], "confidence": "INFERRED", "confidence_score": null},
                {"id": "h2", "label": "Odd", "nodes": ["a"], "confidence": "INFERRED", "confidence_score": "x"}
            ]},
            "nodes": [
                {"id": "a", "label": "A", "source_file": "a.py"},
                {"id": "b", "label": "B", "source_file": "b.py"},
                {"id": "c", "label": "C", "source_file": "c.py"}
            ],
            "links": [
                {"source": "a", "target": "b", "relation": "calls", "confidence": "INFERRED", "confidence_score": null},
                {"source": "b", "target": "c", "relation": "calls", "confidence": "INFERRED", "confidence_score": true},
                {"source": "a", "target": "c", "relation": "calls", "confidence": "INFERRED", "confidence_score": "bad"}
            ]
        }),
        "links",
    )
    .unwrap();
    let out = graphicle::report::generate(
        &g,
        &json!({"communities": {"0": ["a", "b", "c"]}, "cohesion_scores": {}, "community_labels": {},
                "god_node_list": [],
                "surprise_list": [
                    {"source": "a", "target": "b", "relation": "calls", "confidence": "INFERRED",
                     "confidence_score": "bad", "source_files": ["a.py", "b.py"], "note": ""},
                    {"source": "b", "target": "c", "relation": "calls", "confidence": "EXTRACTED",
                     "confidence_score": 5, "source_files": ["b.py", "c.py"], "note": ""}
                ],
                "detection_result": {"total_files": 3, "total_words": 10},
                "token_cost": {}, "root": "proj", "min_community_size": 1,
                "suggested_questions": [], "today": "2026-11-28"}),
    )
    .unwrap();
    assert!(out.contains("## Summary"), "{out}");
    assert!(out.contains("avg confidence: 0.5"), "{out}");
    assert!(out.contains("**Group**"), "{out}");
    assert!(out.contains("**Odd**"), "{out}");
    assert!(out.contains("[INFERRED]"), "{out}");
    assert!(out.contains("[EXTRACTED]"), "{out}");
}
