// Adapted from Graphify 0.9.130 (1db3cbca, #6045), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_chunking.py
//! A semantic result never keeps `EXTRACTED` on an edge or hyperedge whose
//! endpoints are not all AST-origin nodes. Upstream runs the corpus pass
//! with a patched backend; here the merged result of that pass is stamped
//! and downgraded as the pass does at its end.
use graphicle::llm::{downgrade_non_ast_extracted_confidence, stamp_semantic_origin};
use serde_json::json;

#[test]
fn extracted_confidence_is_downgraded_for_a_non_ast_node() {
    let mut merged = json!({
        "nodes": [
            {"id": "svc_class", "source_file": "src/svc.ts", "file_type": "code"},
            {"id": "ghost_method", "source_file": "src/svc.ts", "file_type": "code"},
        ],
        "edges": [
            {"source": "svc_class", "target": "ghost_method", "relation": "method",
             "confidence": "EXTRACTED", "source_file": "plan.md"},
        ],
        "hyperedges": [
            {"id": "h", "nodes": ["svc_class", "ghost_method"], "confidence": "EXTRACTED"},
        ],
    });
    stamp_semantic_origin(&mut merged);
    downgrade_non_ast_extracted_confidence(&mut merged);
    assert_eq!(merged["edges"][0]["confidence"], "INFERRED");
    assert_eq!(merged["hyperedges"][0]["confidence"], "INFERRED");
}

#[test]
fn extracted_confidence_survives_when_both_endpoints_are_ast() {
    let mut merged = json!({
        "nodes": [
            {"id": "real_a", "source_file": "src/a.ts", "file_type": "code", "_origin": "ast"},
            {"id": "real_b", "source_file": "src/a.ts", "file_type": "code", "_origin": "ast"},
        ],
        "edges": [
            {"source": "real_a", "target": "real_b", "relation": "calls",
             "confidence": "EXTRACTED", "source_file": "src/a.ts"},
        ],
        "hyperedges": [],
    });
    stamp_semantic_origin(&mut merged);
    downgrade_non_ast_extracted_confidence(&mut merged);
    assert_eq!(merged["edges"][0]["confidence"], "EXTRACTED");
}

#[test]
fn an_endpoint_this_result_does_not_define_is_not_ast() {
    let mut merged = json!({
        "nodes": [{"id": "real_a", "_origin": "ast"}],
        "edges": [{"source": "real_a", "target": "elsewhere", "relation": "calls", "confidence": "EXTRACTED"}],
    });
    downgrade_non_ast_extracted_confidence(&mut merged);
    assert_eq!(merged["edges"][0]["confidence"], "INFERRED");
}
