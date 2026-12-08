// Adapted from Graphify 0.9.126, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_report.py
//! Smaller Graphify 0.9.126 fixes.
use graphicle::graph::Graph;
use serde_json::json;

/// 409b94d0: null fields and short `source_files` of a surprise print as
/// empty text instead of failing; a non-record surprise is skipped.
#[test]
fn report_handles_null_and_short_surprise_source_files() {
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false, "graph": {},
            "nodes": [{"id": "a"}, {"id": "b"}],
            "links": [{"source": "a", "target": "b", "relation": "calls",
                       "confidence": "EXTRACTED", "confidence_score": 1.0}]
        }),
        "links",
    )
    .unwrap();
    let out = graphicle::report::generate(
        &g,
        &json!({"communities": {"0": ["a", "b"]}, "cohesion_scores": {"0": 1.0},
                "community_labels": {"0": "Core"}, "god_node_list": [],
                "surprise_list": [
                    {"source": 0, "target": "b", "relation": null, "confidence": null,
                     "source_files": null, "note": null},
                    {"source": "a", "target": "b", "relation": "calls", "confidence": "EXTRACTED",
                     "source_files": ["only_one.py"], "note": ""},
                    "not a record"
                ],
                "detection_result": {"total_files": 1, "total_words": 10},
                "token_cost": {"input": 0, "output": 0}, "root": "./project", "min_community_size": 1,
                "suggested_questions": [], "today": "2026-12-09"}),
    )
    .unwrap();
    assert!(out.contains("- `0` --related_to--> `b`  [EXTRACTED]"), "{out}");
    assert!(out.contains("  only_one.py → "), "{out}");
}
