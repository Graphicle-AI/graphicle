// Adapted from Graphify 0.9.125 (ac6d0810, 2d2deaea, 2090439d, 5f70253a,
// dbf7da39, c4ba0beb, 18fd7eab, b6865506, 91e8e323, cc337837, 6213d2c1,
// 3eb6785a, 16b10d99),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_dedup_malformed_entries.py, tests/test_prs_malformed_graph.py,
// tests/test_semantic_cleanup_malformed.py, tests/test_callflow_html_malformed.py,
// tests/test_tree_html_malformed.py, tests/test_export.py, tests/test_serve.py,
// tests/test_serve_affected_seeds.py, tests/test_report.py,
// tests/test_cluster_malformed_weights.py, tests/test_cluster.py
//! Malformed graph data (entries that are not records, null or non-string
//! fields, invalid community ids, malformed tool arguments) is passed over or
//! answered with a structured error instead of aborting the command.
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

// -- dedup --------------------------------------------------------------------

fn dedup(
    nodes: Value,
    edges: Value,
    communities: Value,
    hyperedges: Option<&mut [Value]>,
) -> graphicle::dedup::DedupOutput {
    let options = graphicle::dedup::DedupOptions {
        communities: communities.as_object().unwrap().clone(),
        ..Default::default()
    };
    graphicle::dedup::deduplicate_entities(
        nodes.as_array().unwrap(),
        edges.as_array().unwrap(),
        &options,
        hyperedges,
        None,
    )
    .unwrap()
}

#[test]
fn dedup_skips_non_dict_nodes_edges_and_hyperedges() {
    let nodes = json!([
        "not-a-dict", null, 42,
        {"id": "cache_service", "label": "Cache Service", "source_file": "test.md"},
        {"id": "cache_service_2", "label": "cache service", "source_file": "test.md"},
        {"id": "null_lbl", "label": null, "source_file": null, "file_type": "document"},
        {"id": "int_lbl", "label": 999, "source_file": "doc3.md", "file_type": "document"},
    ]);
    let edges = json!(["bad-edge", null, {"source": "cache_service_2", "target": "int_lbl", "relation": "references"}]);
    let mut hyperedges = vec![
        json!("bad-hyperedge"),
        Value::Null,
        json!({"id": "he1", "label": "Pipeline", "nodes": ["cache_service", "cache_service_2", "int_lbl"]}),
    ];
    let out = dedup(
        nodes,
        edges,
        json!({"cache_service": 0, "cache_service_2": 0, "null_lbl": 0, "int_lbl": 0}),
        Some(&mut hyperedges),
    );
    let surviving: BTreeSet<String> = out.nodes.iter().map(|n| s(&n["id"])).collect();
    let winner = if surviving.contains("cache_service") {
        "cache_service"
    } else {
        "cache_service_2"
    };
    let expected: BTreeSet<String> = [winner, "null_lbl", "int_lbl"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(surviving, expected);
    assert_eq!(out.edges.len(), 1);
    assert_eq!(out.edges[0]["source"], winner);
    assert_eq!(out.edges[0]["target"], "int_lbl");
    assert_eq!(hyperedges[2]["nodes"], json!([winner, "int_lbl"]));
}

#[test]
fn dedup_handles_non_dict_entries_with_single_valid_node() {
    let out = dedup(
        json!(["stray", null, {"id": "only", "label": null, "source_file": null}]),
        json!(["stray-edge", null]),
        json!({"only": 0}),
        None,
    );
    assert_eq!(
        out.nodes.iter().map(|n| s(&n["id"])).collect::<Vec<_>>(),
        ["only"]
    );
    assert!(out.edges.is_empty());
}

// -- prs ----------------------------------------------------------------------

#[test]
fn compute_pr_impact_skips_invalid_communities_and_non_str_paths() {
    let nodes = json!([
        {"id": "bad_comm", "label": "x", "source_file": "src/app.py", "community": "not-an-int"},
        {"id": "bool_comm", "label": "b", "source_file": "src/app.py", "community": true},
        {"id": "int_src", "label": "i", "source_file": 123, "community": 9},
        {"id": "none_src", "label": "n", "source_file": null, "community": 8},
        {"id": "good", "label": "run", "source_file": "src/app.py", "community": 2},
        {"id": "other", "label": "db", "source_file": "src/db.py", "community": 5},
        "bad-entry", null,
    ]);
    let index = graphicle::prs::ImpactIndex::from_nodes(nodes.as_array().unwrap().iter()).unwrap();
    assert_eq!(index.impact(&["src/app.py".to_string()]), (vec![2], 3));
}

#[test]
fn build_community_labels_handles_malformed_data_and_non_string_labels() {
    use graphicle::prs::build_community_labels;
    assert_eq!(
        build_community_labels(&json!(["not-a-dict"]), 4).unwrap(),
        json!({})
    );
    assert_eq!(
        build_community_labels(&json!({"nodes": "not-a-list"}), 4).unwrap(),
        json!({})
    );
    let data = json!({"nodes": [
        "bad-node-str", null,
        {"id": "skip_comm", "label": "ignored", "community": "bad"},
        {"id": "skip_bool", "label": "bool_c", "community": true},
        {"id": "fallback_id", "label": null, "community": 1},
        {"id": "num_lbl", "label": 404, "community": 1},
        {"id": "good", "label": "CoreService", "community": "2"},
    ]});
    assert_eq!(
        build_community_labels(&data, 4).unwrap(),
        json!({"1": ["fallback_id", "404"], "2": ["CoreService"]})
    );
}

// -- semantic cleanup -----------------------------------------------------------

#[test]
fn sanitize_skips_non_dict_entries_and_non_string_fields() {
    let prose = "Decision: cache extracted AST fragments in graphify-out/cache so unchanged files never re-run expensive tree-sitter passes across runs.";
    let mut fragment = json!({
        "nodes": [
            "bad-node-str", null, 42,
            {"id": null, "label": "null_id"},
            {"id": 123, "label": "int_id"},
            {"id": ["unhashable"], "label": "list_id"},
            {"id": "bad_ft", "label": null, "file_type": ["unhashable"]},
            {"id": "rat_none", "label": null, "file_type": "rationale"},
            {"id": "rat_ok", "label": prose, "file_type": "rationale"},
            {"id": "svc", "label": "CacheService", "file_type": "code", "rationale": 123},
            {"id": "cfg", "label": 999, "file_type": null},
        ],
        "edges": [
            "bad-edge-str", null,
            {"source": ["unhashable"], "target": "svc", "relation": "rationale_for"},
            {"source": "rat_none", "target": "svc", "relation": "rationale_for"},
            {"source": "rat_ok", "target": "svc", "relation": "rationale_for"},
            {"source": "svc", "target": "cfg", "relation": "uses"},
        ],
        "hyperedges": [
            "bad-hyperedge", null,
            {"id": "he1", "label": "Group", "nodes": ["svc", "cfg", null, 123]},
            {"id": "he_drop", "label": "Dropped", "nodes": ["rat_ok"]},
        ],
    });
    graphicle::semantic_cleanup::sanitize_semantic_fragment(&mut fragment).unwrap();
    let ids: BTreeSet<String> = fragment["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| s(&n["id"]))
        .collect();
    assert_eq!(
        ids,
        ["bad_ft", "cfg", "svc"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    let svc = fragment["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "svc")
        .unwrap();
    assert!(s(&svc["rationale"]).contains(prose));
    assert_eq!(
        fragment["edges"],
        json!([{"source": "svc", "target": "cfg", "relation": "uses"}])
    );
    assert_eq!(fragment["hyperedges"].as_array().unwrap().len(), 1);
    assert_eq!(fragment["hyperedges"][0]["nodes"], json!(["svc", "cfg"]));
}

#[test]
fn sanitize_handles_non_list_containers() {
    let mut fragment = json!({"nodes": "not-a-list", "edges": null, "hyperedges": "not-a-list"});
    graphicle::semantic_cleanup::sanitize_semantic_fragment(&mut fragment).unwrap();
    assert_eq!(fragment["nodes"], json!([]));
    assert_eq!(fragment["edges"], json!([]));
    assert_eq!(fragment["hyperedges"], json!([]));
}

// -- callflow HTML --------------------------------------------------------------

fn callflow(base: &Path, graph: Value, labels: Option<Value>, sections: Option<Value>) -> String {
    let out = base.join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("graph.json"), graph.to_string()).unwrap();
    if let Some(labels) = labels {
        fs::write(out.join(".graphicle_labels.json"), labels.to_string()).unwrap();
    }
    let sections_path = sections.map(|sections| {
        let path = base.join("sections.json");
        fs::write(&path, sections.to_string()).unwrap();
        path.to_string_lossy().into_owned()
    });
    let options = graphicle::callflow_html::CallflowOptions {
        project: Some(base.to_string_lossy().into_owned()),
        output: Some(base.join("callflow.html").to_string_lossy().into_owned()),
        sections: sections_path,
        max_sections: 4,
        ..Default::default()
    };
    let written =
        graphicle::callflow_html::write_callflow_html(&options, Some("2026-12-08")).unwrap();
    fs::read_to_string(written.path).unwrap()
}

#[test]
fn write_callflow_html_handles_malformed_nodes_links_and_hyperedges() {
    let dir = tempfile::tempdir().unwrap();
    let graph = json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [
            "bad-node-str", null, 42,
            {"id": null, "label": null, "source_file": 123, "community": "not-int"},
            {"id": "api", "label": "ApiClient", "source_file": "src/api.py", "file_type": "code", "community": 0},
            {"id": "run", "label": 999, "source_file": "src/main.py", "file_type": "code", "community": 0},
        ],
        "links": [
            "bad-link-str", null,
            {"source": "run", "target": "api", "relation": "calls", "confidence": "EXTRACTED", "confidence_score": "invalid", "weight": "bad"},
            {"source": null, "target": "api", "relation": null},
            {"source": "run", "target": "api", "relation": "calls", "confidence": "EXTRACTED", "confidence_score": 1.0},
        ],
        "hyperedges": [
            "bad-hyperedge", null,
            {"id": null, "label": null, "nodes": null, "relation": null},
            {"id": "he_int", "label": "IntNodes", "nodes": 42, "relation": "groups"},
            {"id": "he1", "label": "Flow", "nodes": ["run", "api"], "relation": "pipeline"},
        ],
    });
    let content = callflow(dir.path(), graph, Some(json!(["not", "a", "dict"])), None);
    assert!(content.contains("ApiClient"));
    assert!(content.contains("Flow"));
    assert!(
        content.contains("<tr><td>Hyperedges</td><td>3</td></tr>"),
        "{content}"
    );
}

#[test]
fn write_callflow_html_handles_malformed_sections_and_null_labels() {
    let dir = tempfile::tempdir().unwrap();
    let graph = json!({
        "nodes": [
            {"id": "a", "label": "AlphaService", "source_file": "src/a.py", "file_type": "code", "community": 0},
            {"id": "b", "label": "BetaWorker", "source_file": "src/b.py", "file_type": "code", "community": 1},
        ],
        "links": [{"source": "a", "target": "b", "relation": "calls", "confidence_score": null}],
    });
    let content = callflow(
        dir.path(),
        graph,
        Some(json!({"0": null, "1": "   "})),
        None,
    );
    assert!(content.contains("AlphaService") && content.contains("BetaWorker"));
    assert!(!content.contains(". None<"));
}

#[test]
fn write_callflow_html_skips_non_dict_sections_file_entries() {
    let dir = tempfile::tempdir().unwrap();
    let graph = json!({
        "nodes": [
            {"id": "a", "label": "AlphaService", "source_file": "src/a.py", "file_type": "code", "community": 0},
            {"id": "b", "label": "BetaWorker", "source_file": "src/b.py", "file_type": "code", "community": 1},
        ],
        "links": [{"source": "a", "target": "b", "relation": "calls"}],
    });
    let sections = json!([
        "not-a-section-dict", null,
        {"id": "sec0", "name": null, "communities": "bad-comm-type"},
        {"id": "sec1", "name": "Core", "communities": [0, 1]},
    ]);
    let content = callflow(dir.path(), graph, None, Some(sections));
    assert!(content.contains("Core") && content.contains("AlphaService"));
}

// -- tree HTML ------------------------------------------------------------------

#[test]
fn build_tree_skips_non_dict_nodes_and_non_string_source_file() {
    let graph = json!({"nodes": [
        "stray-string-entry", null, 42,
        {"id": "bad_int_src", "label": "bad_fn", "source_file": 456, "file_type": "code"},
        {"id": "bad_none_src", "label": "none_fn", "source_file": null, "file_type": "code"},
        {"id": "blank_src", "label": "blank_fn", "source_file": "   ", "file_type": "code"},
        {"id": "good_fn", "label": "good_fn", "source_file": "src/app.py", "file_type": "code"},
    ], "links": []});
    let rendered = graphicle::tree_html::build_tree(&graph, Some("src"), 200, None)
        .unwrap()
        .to_string();
    assert!(
        rendered.contains("good_fn") && rendered.contains("app.py"),
        "{rendered}"
    );
}

#[test]
fn build_tree_coerces_null_and_numeric_labels_for_code_nodes() {
    let graph = json!({"nodes": [
        {"id": "n_none", "label": null, "source_file": "src/app.py", "file_type": "code"},
        {"id": 999, "label": 123, "source_file": "src/app.py", "file_type": "code"},
        {"id": 777, "source_file": "src/app.py", "file_type": "code"},
        {"id": "real_sym", "label": "helper", "source_file": "src/app.py", "file_type": "code"},
    ], "links": []});
    let rendered = graphicle::tree_html::build_tree(&graph, Some("src"), 200, None)
        .unwrap()
        .to_string();
    for word in ["helper", "123", "777"] {
        assert!(rendered.contains(word), "{word}: {rendered}");
    }
}

#[test]
fn write_tree_html_handles_malformed_graph_json() {
    let dir = tempfile::tempdir().unwrap();
    let graph_path = dir.path().join("graph.json");
    let out_path = dir.path().join("tree.html");
    fs::write(
        &graph_path,
        json!({"nodes": [
            "bad-entry",
            {"id": 1, "label": null, "source_file": 456, "file_type": "code"},
            {"id": 2, "label": 99, "source_file": "pkg/mod.py", "file_type": "code"},
            {"id": "sym", "label": "run_job", "source_file": "pkg/mod.py", "file_type": "code"},
        ], "links": []})
        .to_string(),
    )
    .unwrap();
    graphicle::tree_html::write_tree_html(&graph_path, &out_path, Some("pkg"), 200, None).unwrap();
    let html = fs::read_to_string(&out_path).unwrap();
    assert!(html.contains("run_job") && html.contains("mod.py"));
}

// -- Obsidian export ------------------------------------------------------------

#[test]
fn obsidian_tag_and_to_obsidian_handle_null_and_non_string_values() {
    assert_eq!(graphicle::export::obsidian_tag(""), "unnamed");
    assert_eq!(graphicle::export::obsidian_tag("123"), "c123");
    let g = Graph::from_node_link(
        &json!({
            "directed": true, "multigraph": false, "graph": {},
            "nodes": [
                {"id": "a", "label": "Alpha", "file_type": "code", "source_file": "a.py"},
                {"id": "b", "label": "Beta", "file_type": null, "source_file": null},
            ],
            "links": [{"source": "a", "target": "b", "relation": null, "confidence": null}],
        }),
        "links",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("obs");
    let options = graphicle::export::VaultOptions {
        community_labels: [(0, Value::Null)].into_iter().collect(),
        ..Default::default()
    };
    let communities = vec![(0, vec![json!("a"), json!("b")])];
    let mut d = graphicle::build::Diagnostics::default();
    graphicle::export::to_obsidian(&g, &communities, &out, &options, &mut d).unwrap();
    let alpha = fs::read_to_string(out.join("Alpha.md")).unwrap();
    assert!(alpha.contains("graphicle/EXTRACTED"), "{alpha}");
    assert!(alpha.contains("community/unnamed"), "{alpha}");
}

// -- serve ----------------------------------------------------------------------

fn context(graph: Value) -> graphicle::serve::GraphContext {
    graphicle::serve::GraphContext::new(Graph::from_node_link(&graph, "links").unwrap()).unwrap()
}

#[test]
fn mcp_tools_reject_malformed_numeric_arguments() {
    let ctx = context(json!({
        "directed": true, "multigraph": false, "graph": {},
        "nodes": [
            {"id": "helper", "label": "helper()", "source_file": "a.py", "community": 0},
            {"id": "main", "label": "main()", "source_file": "a.py", "community": 0},
        ],
        "links": [{"source": "main", "target": "helper", "relation": "calls"}],
    }));
    let call = |name: &str, args: Value| {
        graphicle::serve::call_graph_tool(&ctx, name, &args, None).unwrap()
    };
    assert!(
        call("query_graph", json!({"question": "helper", "depth": "bad"}))
            .contains("error: depth must be an integer")
    );
    assert!(
        call(
            "query_graph",
            json!({"question": "helper", "token_budget": true})
        )
        .contains("error: token_budget must be an integer")
    );
    assert!(call("get_community", json!({})).contains("error: community_id must be an integer"));
    assert!(
        call("get_community", json!({"community_id": "bad"}))
            .contains("error: community_id must be an integer")
    );
    assert!(call("god_nodes", json!({"top_n": "bad"})).contains("error: top_n must be an integer"));
    assert!(
        call("god_nodes", json!({"exclude_hubs_percentile": "bad"}))
            .contains("error: exclude_hubs_percentile must be a number")
    );
    // Integer strings count (upstream's `int()`).
    assert!(call("get_community", json!({"community_id": "0"})).contains("helper()"));
}

#[test]
fn query_graph_handles_mixed_int_and_str_node_ids() {
    let ctx = context(json!({
        "directed": true, "multigraph": false, "graph": {},
        "nodes": [
            {"id": 1, "label": "alpha", "file_type": "code", "source_file": "a.py"},
            {"id": "2", "label": "beta", "file_type": "code", "source_file": "b.py"},
        ],
        "links": [
            {"source": 1, "target": "2", "relation": "calls", "confidence": "EXTRACTED"},
            {"source": "2", "target": 1, "relation": "calls", "confidence": "EXTRACTED"},
        ],
    }));
    for mode in ["bfs", "dfs"] {
        let out = graphicle::serve::call_graph_tool(
            &ctx,
            "query_graph",
            &json!({"question": "alpha", "mode": mode, "depth": 2}),
            None,
        )
        .unwrap();
        assert!(out.contains("beta"), "{mode}: {out}");
    }
}

#[test]
fn shortest_path_handles_null_empty_and_non_string_labels() {
    let ctx = context(json!({
        "directed": true, "multigraph": false, "graph": {},
        "nodes": [
            {"id": 1, "label": null, "file_type": "code", "source_file": "a.py"},
            {"id": "2", "label": 0, "file_type": "code", "source_file": "b.py"},
            {"id": "3", "label": "", "file_type": "code", "source_file": "c.py"},
        ],
        "links": [
            {"source": 1, "target": "2", "relation": null, "confidence": null},
            {"source": "2", "target": "3", "relation": "calls", "confidence": "EXTRACTED"},
        ],
    }));
    let out = graphicle::serve::call_graph_tool(
        &ctx,
        "shortest_path",
        &json!({"source": "1", "target": "3"}),
        None,
    )
    .unwrap();
    assert!(out.contains("Shortest path (2 hops):"), "{out}");
    assert!(
        out.contains("1 --related--> 0 --calls [EXTRACTED]--> 3"),
        "{out}"
    );
}

// -- report ---------------------------------------------------------------------

#[test]
fn report_handles_null_and_non_string_hyperedge_fields() {
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false,
            "graph": {"hyperedges": [
                {"id": "h1", "label": null, "nodes": null, "confidence": null},
                {"id": "h2", "label": 0, "nodes": [1, "b"], "confidence": "INFERRED"},
                {"id": 0, "label": null, "nodes": ["a"], "confidence": "INFERRED"},
                "not-a-record"
            ]},
            "nodes": [{"id": "a", "label": "a"}, {"id": "b", "label": "b"}],
            "links": [{"source": "a", "target": "b", "relation": "calls", "confidence": "EXTRACTED", "confidence_score": 1.0}],
        }),
        "links",
    )
    .unwrap();
    let out = graphicle::report::generate(
        &g,
        &json!({"communities": {"0": ["a", "b"]}, "cohesion_scores": {"0": 1.0}, "community_labels": {"0": "Core"},
                "god_node_list": [], "surprise_list": [],
                "detection_result": {"total_files": 1, "total_words": 10},
                "token_cost": {"input": 0, "output": 0}, "root": "./project", "min_community_size": 1,
                "suggested_questions": [], "today": "2026-12-08"}),
    )
    .unwrap();
    assert!(out.contains("- **h1** —  [INFERRED]"), "{out}");
    assert!(out.contains("- **0** — 1, b [INFERRED]"), "{out}");
    assert!(out.contains("- **0** — a [INFERRED]"), "{out}");
}

// -- cluster (3eb6785a, 16b10d99) -------------------------------------------------

fn members(communities: &graphicle::cluster::Communities) -> BTreeSet<String> {
    communities
        .iter()
        .flat_map(|(_, ns)| ns.iter().map(s))
        .collect()
}

/// A JSON number cannot be non-finite, so `nan`/`inf` weights are the
/// strings Python's `float()` reads as such.
#[test]
fn cluster_handles_null_bool_string_negative_and_non_finite_weights() {
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false, "graph": {},
            "nodes": (["a", "b", "c", "d", "e", "f", "g", "h"].iter().map(|n| json!({"id": n, "label": n})).collect::<Vec<_>>()),
            "links": [
                {"source": "a", "target": "b", "weight": null, "confidence": "EXTRACTED"},
                {"source": "b", "target": "c", "weight": "nan_str", "confidence": "AMBIGUOUS"},
                {"source": "c", "target": "d", "weight": true, "confidence": "EXTRACTED"},
                {"source": "d", "target": "e", "weight": "nan", "confidence": "INFERRED"},
                {"source": "e", "target": "f", "weight": "inf", "confidence": "AMBIGUOUS"},
                {"source": "f", "target": "g", "weight": -2.5, "confidence": "EXTRACTED"},
                {"source": "g", "target": "h", "weight": 1e300, "confidence": "AMBIGUOUS"},
                {"source": "a", "target": "h", "weight": "2.5", "confidence": "EXTRACTED"},
            ],
        }),
        "links",
    )
    .unwrap();
    for backend in ["auto", "louvain"] {
        let communities = graphicle::cluster::cluster(&g, 1.0, None, backend).unwrap();
        let expected: BTreeSet<String> = "abcdefgh".chars().map(|c| c.to_string()).collect();
        assert_eq!(members(&communities), expected, "{backend}");
        assert_eq!(
            graphicle::cluster::cluster(&g, 1.0, None, backend).unwrap(),
            communities
        );
    }
}

#[test]
fn cluster_digraph_and_multigraph_survive_malformed_weights() {
    let dg = Graph::from_node_link(
        &json!({
            "directed": true, "multigraph": false, "graph": {},
            "nodes": [{"id": "x"}, {"id": "y"}, {"id": "z"}],
            "links": [
                {"source": "x", "target": "y", "weight": null, "confidence": "EXTRACTED"},
                {"source": "y", "target": "x", "weight": "bad", "confidence": "AMBIGUOUS"},
                {"source": "y", "target": "z", "weight": "nan", "confidence": "EXTRACTED"},
            ],
        }),
        "links",
    )
    .unwrap();
    let found = members(&graphicle::cluster::cluster(&dg, 1.0, None, "auto").unwrap());
    assert_eq!(
        found,
        ["x", "y", "z"].iter().map(|s| s.to_string()).collect()
    );
    let mg = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": true, "graph": {},
            "nodes": [{"id": "p"}, {"id": "q"}],
            "links": [
                {"source": "p", "target": "q", "key": 0, "weight": "bad"},
                {"source": "p", "target": "q", "key": 1, "weight": "inf"},
            ],
        }),
        "links",
    )
    .unwrap();
    let found = members(&graphicle::cluster::cluster(&mg, 1.0, None, "auto").unwrap());
    assert_eq!(found, ["p", "q"].iter().map(|s| s.to_string()).collect());
}

/// Upstream forces the networkx Louvain fallback; the port's Louvain backend
/// is named directly.
#[test]
fn cluster_string_weight_survives_louvain_fallback() {
    let g = Graph::from_node_link(
        &json!({
            "directed": false, "multigraph": false, "graph": {},
            "nodes": ("abcdef".chars().map(|n| json!({"id": n.to_string(), "label": n.to_string()})).collect::<Vec<_>>()),
            "links": [
                {"source": "a", "target": "b", "weight": "2.5", "confidence": "EXTRACTED"},
                {"source": "b", "target": "c", "weight": 3.0, "confidence": "EXTRACTED"},
                {"source": "c", "target": "d", "weight": null, "confidence": "EXTRACTED"},
                {"source": "d", "target": "e", "weight": "bad", "confidence": "EXTRACTED"},
                {"source": "e", "target": "f", "weight": "nan", "confidence": "EXTRACTED"},
                {"source": "a", "target": "f", "weight": 2, "confidence": "AMBIGUOUS"},
            ],
        }),
        "links",
    )
    .unwrap();
    let communities = graphicle::cluster::cluster_with(&g, 1.0, None, "louvain", 0.5).unwrap();
    let expected: BTreeSet<String> = "abcdef".chars().map(|c| c.to_string()).collect();
    assert_eq!(members(&communities), expected);
}
