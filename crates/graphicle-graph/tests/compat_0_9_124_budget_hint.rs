// Adapted from Graphify 0.9.124 (bb4f0b83, #5628), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_serve.py
//! The over-budget notices give guidance that works on any graph: a smaller
//! traversal depth or get_node, never a call-context filter a document
//! graph has no edges for.
use serde_json::{Value, json};

fn serve(action: &str, request: Value) -> Value {
    let mut request = request;
    request["operation"] = json!("serve");
    request["action"] = json!(action);
    graphicle::dispatch(&request).unwrap()
}

#[test]
fn budget_hint_for_document_edges_without_call_context() {
    let ids: Vec<String> = (0..12).map(|n| format!("doc{n}")).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    let mut pairs = vec![];
    for i in 0..sorted.len() {
        for j in i + 1..sorted.len() {
            pairs.push((sorted[i].clone(), sorted[j].clone()));
        }
    }
    let nodes: Vec<Value> = ids.iter().map(|id| json!({"id": id})).collect();
    let links: Vec<Value> = pairs
        .iter()
        .map(|(a, b)| json!({"source": a, "target": b, "relation": "references"}))
        .collect();
    let graph = json!({"directed": false, "multigraph": false, "graph": {}, "nodes": nodes, "links": links});
    let edges: Vec<Value> = pairs.iter().map(|(a, b)| json!([a, b])).collect();
    for (budget, notice) in [(20, "TRUNCATED"), (240, "Complete answer over budget")] {
        let text = serve(
            "subgraph_text",
            json!({"graph": graph, "nodes": ids, "edges": edges, "token_budget": budget, "seeds": []}),
        );
        let text = text.as_str().unwrap();
        assert!(text.contains(notice), "{budget}: {text}");
        assert!(text.contains("get_node"), "{budget}: {text}");
        assert!(
            !text.contains("context_filter=['call']"),
            "{budget}: {text}"
        );
    }
}
