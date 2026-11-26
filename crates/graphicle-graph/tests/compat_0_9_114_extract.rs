// Adapted from Graphify 0.9.114, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_ast_semantic_tie.py, tests/test_build.py,
// tests/test_serve.py, tests/test_java_lombok_getters.py
//! Build, serve and extraction changes ported from Graphify 0.9.114: an
//! AST edge wins a tie with its semantic copy (#5334), only a member's
//! usage edge loses to its membership edge (#2391), a `call` filter keeps
//! cross-repo calls, and Lombok `@Getter` getters (#5148).
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::path::PathBuf;

fn build(extraction: Value) -> graphicle::graph::Graph {
    let mut d = graphicle::build::Diagnostics::default();
    graphicle::build::build_from_json(&mut extraction.clone(), false, None, &mut d).unwrap()
}

fn edge(g: &graphicle::graph::Graph, a: &str, b: &str) -> Value {
    let edges = g.edges_between(&json!(a), &json!(b));
    assert_eq!(edges.len(), 1, "{a} {b}");
    serde_json::to_value(&edges[0].attributes).unwrap()
}

fn nodes() -> Value {
    json!([
        {"id": "service_place", "label": ".place()", "file_type": "code", "source_file": "src/service.py", "source_location": "L5", "_origin": "ast"},
        {"id": "helpers_normalize", "label": "normalize()", "file_type": "code", "source_file": "src/helpers.py", "source_location": "L1", "_origin": "ast"},
    ])
}

#[test]
fn ast_edge_wins_a_tie_with_its_semantic_copy() {
    let ast = json!({"source": "service_place", "target": "helpers_normalize", "relation": "calls", "confidence": "EXTRACTED", "source_file": "src/service.py", "source_location": "L6", "_origin": "ast"});
    let copy = json!({"source": "service_place", "target": "helpers_normalize", "relation": "calls", "confidence": "EXTRACTED", "confidence_score": 1.0, "source_file": "docs/notes.md", "source_location": "L3", "_origin": "semantic"});
    for edges in [vec![ast.clone(), copy.clone()], vec![copy.clone(), ast.clone()]] {
        let g = build(json!({"nodes": nodes(), "edges": edges, "hyperedges": []}));
        let kept = edge(&g, "service_place", "helpers_normalize");
        assert_eq!(kept["_origin"], "ast", "{kept}");
        assert_eq!(kept["source_file"], "src/service.py");
        assert_eq!(kept["source_location"], "L6");
    }
    // Arriving second, the AST edge wins despite a lower score.
    let mut scored = ast.clone();
    scored["confidence_score"] = json!(0.85);
    let g = build(json!({"nodes": nodes(), "edges": [copy, scored], "hyperedges": []}));
    assert_eq!(edge(&g, "service_place", "helpers_normalize")["_origin"], "ast");
}

fn member_pair(structural: &str, back: &str, owner_first: bool) -> Value {
    let (src, tgt) = if owner_first { ("a", "b") } else { ("b", "a") };
    let g = build(json!({
        "nodes": [
            {"id": "a", "label": "A", "file_type": "code", "source_file": "a.py"},
            {"id": "b", "label": "B", "file_type": "code", "source_file": "a.py"},
        ],
        "edges": [
            {"source": src, "target": tgt, "relation": structural, "confidence": "EXTRACTED", "source_file": "a.py", "source_location": "L4"},
            {"source": tgt, "target": src, "relation": back, "confidence": "EXTRACTED", "source_file": "a.py", "source_location": "L5"},
        ],
    }));
    edge(&g, "a", "b")
}

#[test]
fn membership_beats_only_an_opposite_usage_edge() {
    for structural in ["method", "contains"] {
        for owner_first in [true, false] {
            for usage in ["calls", "indirect_call", "instantiates", "uses_static_prop", "references_constant"] {
                let kept = member_pair(structural, usage, owner_first);
                assert_eq!(kept["relation"], structural, "{usage}");
            }
            for other in ["inherits", "implements", "imports_from", "custom_rel"] {
                let kept = member_pair(structural, other, owner_first);
                assert_eq!(kept["relation"], other, "{other}");
            }
        }
    }
}

#[test]
fn call_filter_keeps_cross_repo_calls() {
    let data = json!({"directed": false, "multigraph": false, "graph": {},
        "nodes": [{"id": "a", "label": "a()"}, {"id": "b", "label": "b()"}, {"id": "c", "label": "C"}],
        "links": [
            {"source": "a", "target": "b", "relation": "calls", "context": "cross_repo"},
            {"source": "a", "target": "c", "relation": "references", "context": "cross_repo"},
        ]});
    let g = graphicle::paths::load_node_link_graph(&data).unwrap();
    let h = graphicle::serve_text::filter_contexts(&g, &["call".to_string()]).unwrap();
    let relations = h
        .iter_edges()
        .map(|(_, _, e)| e.attributes.get("relation").cloned().unwrap_or(Value::Null))
        .collect::<Vec<_>>();
    assert_eq!(relations, vec![json!("calls")]);
}

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<PathBuf>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn lombok_getter_types_a_chain() {
    let r = run(&[
        (
            "Model.java",
            "import lombok.Getter;\npublic class Model {\n  @Getter private static Model instance = new Model();\n  @Getter(AccessLevel.NONE) private Worker hidden;\n  public void work() {}\n}\n",
        ),
        (
            "Use.java",
            "class Use {\n  void go() { Model.getInstance().work(); }\n}\n",
        ),
    ]);
    let nodes = r["nodes"].as_array().unwrap();
    let id = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .map(|n| n["id"].as_str().unwrap().to_string())
    };
    let getter = id(".getInstance()").expect("getter node");
    assert!(id(".getHidden()").is_none());
    let getter_node = nodes.iter().find(|n| n["id"] == getter.as_str()).unwrap();
    assert_eq!(getter_node["metadata"]["lombok"], "Getter");
    let calls = r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (e["source"].as_str().unwrap(), e["target"].as_str().unwrap()))
        .collect::<Vec<_>>();
    let go = id(".go()").unwrap();
    assert!(calls.contains(&(go.as_str(), getter.as_str())), "{calls:?}");
    assert!(calls.contains(&(go.as_str(), id(".work()").unwrap().as_str())), "{calls:?}");
}
