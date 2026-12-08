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
    assert!(
        out.contains("- `0` --related_to--> `b`  [EXTRACTED]"),
        "{out}"
    );
    assert!(out.contains("  only_one.py → "), "{out}");
}

/// 01323c92: the SVG export lays out a graph whose edge weights are null,
/// bools, text or not finite (JSON cannot hold NaN or infinity, so those
/// arrive as text), and leaves the caller's graph unchanged; a null
/// community label shows the community id.
#[test]
fn to_svg_handles_null_bool_string_and_non_finite_weights() {
    let nodes = ["a", "b", "c", "d", "e", "f", "g"]
        .iter()
        .map(|id| match *id {
            "a" => json!({"id": "a", "label": null}),
            "b" => json!({"id": "b", "label": 123}),
            _ => json!({"id": id, "label": id}),
        })
        .collect::<Vec<_>>();
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false, "graph": {}, "nodes": nodes,
            "links": [
                {"source": "a", "target": "b", "weight": null, "confidence": null},
                {"source": "b", "target": "c", "weight": "nan_str", "confidence": "EXTRACTED"},
                {"source": "c", "target": "d", "weight": true, "confidence": "INFERRED"},
                {"source": "d", "target": "e", "weight": "nan", "confidence": "EXTRACTED"},
                {"source": "e", "target": "f", "weight": "inf", "confidence": "EXTRACTED"},
                {"source": "f", "target": "g", "weight": "2.5", "confidence": "EXTRACTED"}
            ]
        }),
        "links",
    )
    .unwrap();
    let before = g.to_node_link("links");
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("graph.svg");
    let communities = vec![(
        0i64,
        ["a", "b", "c", "d", "e", "f", "g"]
            .iter()
            .map(|n| json!(n))
            .collect(),
    )];
    let labels = std::collections::BTreeMap::from([(0i64, serde_json::Value::Null)]);
    graphicle::export::to_svg(&g, &communities, &out, &labels, (20.0, 14.0)).unwrap();
    let svg = std::fs::read_to_string(&out).unwrap();
    assert!(svg.contains("<svg"), "{svg}");
    assert!(svg.contains("</svg>"), "{svg}");
    assert!(svg.contains("0 (7)"), "{svg}");
    assert_eq!(g.to_node_link("links"), before);
}
