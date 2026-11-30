// Adapted from Graphify 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_serve_affected.py, tests/test_cluster.py,
// tests/test_export.py, tests/test_python_local_imports.py
//! Changes ported from Graphify 0.9.120: the MCP `affected` tool and
//! `seeds` on `query_graph` (#5254), cohesion bounded to [0, 1], exporters
//! falling back to the node id for a null label, and function-local Python
//! imports (#5421).
use serde_json::{Value, json};

#[test]
fn mcp_lists_the_affected_tool_and_query_seeds() {
    let tools = graphicle::serve::tools_list();
    let tools = tools.as_array().unwrap();
    let affected = tools.iter().find(|t| t["name"] == "affected").unwrap();
    assert_eq!(affected["inputSchema"]["required"], json!(["target"]));
    let query = tools.iter().find(|t| t["name"] == "query_graph").unwrap();
    assert_eq!(query["inputSchema"]["properties"]["seeds"]["type"], "array");
}

#[test]
fn cohesion_stays_within_one_on_multigraphs() {
    let data = json!({"directed": true, "multigraph": true, "graph": {},
    "nodes": [{"id": "a"}, {"id": "b"}],
    "links": [
        {"source": "a", "target": "b", "relation": "calls"},
        {"source": "b", "target": "a", "relation": "calls"},
        {"source": "a", "target": "b", "relation": "uses"},
    ]});
    let g = graphicle::paths::load_node_link_graph(&data).unwrap();
    let score = graphicle::cluster::cohesion_score(&g, &[json!("a"), json!("b")]);
    assert!((score - 1.0).abs() < 1e-9, "{score}");
}

#[test]
fn python_local_import_shadows_a_same_file_twin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("app.py");
    std::fs::write(
        &path,
        "def main():\n    return 1\n\ndef caller():\n    from external_pkg import main\n    return main()\n\ndef other():\n    return main()\n",
    )
    .unwrap();
    let r = graphicle::api::extract(
        &[path],
        &graphicle::api::ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let nodes = r["nodes"].as_array().unwrap();
    let id = |label: &str| {
        nodes
            .iter()
            .find(|n| n["label"] == label)
            .map(|n| n["id"].clone())
            .unwrap_or(Value::Null)
    };
    let calls = |from: &str| {
        r["edges"].as_array().unwrap().iter().any(|e| {
            e["relation"] == "calls" && e["source"] == id(from) && e["target"] == id("main()")
        })
    };
    assert!(!calls("caller()"), "{:?}", r["edges"]);
    assert!(calls("other()"), "{:?}", r["edges"]);
}

#[test]
fn exporters_make_the_destination_folder_and_take_null_labels() {
    let data = json!({"directed": false, "multigraph": false, "graph": {},
        "nodes": [{"id": "a", "label": null}, {"id": "b", "label": ""}],
        "links": [{"source": "a", "target": "b", "relation": "calls", "confidence": "EXTRACTED"}]});
    let g = graphicle::paths::load_node_link_graph(&data).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cypher = dir.path().join("nested/one/graph.cypher");
    graphicle::export::to_cypher(&g, &cypher).unwrap();
    let text = std::fs::read_to_string(&cypher).unwrap();
    assert!(text.ends_with('\n'));
    assert!(text.contains("'a'"), "{text}");
    let graphml = dir.path().join("nested/two/graph.graphml");
    graphicle::export::to_graphml(&g, &Vec::new(), &graphml).unwrap();
    assert!(graphml.is_file());
}

/// Graphify 0.9.112 (66a6e8df): a heading at a `_doc` id is no semantic
/// twin of the page, and a folded page keeps its structural metadata.
#[test]
fn doc_twin_fold_keeps_structure() {
    let extraction = json!({
        "nodes": [
            {"id": "notes", "label": "notes.md", "file_type": "document", "source_file": "notes.md", "node_kind": "page", "_origin": "ast"},
            {"id": "notes_doc", "label": "Notes", "file_type": "document", "source_file": "notes.md", "_origin": "semantic"},
            {"id": "intro", "label": "Intro", "file_type": "document", "source_file": "notes.md", "node_kind": "heading"},
            {"id": "intro_doc", "label": "Intro doc", "file_type": "document", "source_file": "notes.md"},
        ],
        "edges": [],
    });
    let mut d = graphicle::build::Diagnostics::default();
    let g =
        graphicle::build::build_from_json(&mut extraction.clone(), false, None, &mut d).unwrap();
    assert!(g.node_index(&json!("notes")).is_none());
    let doc = g.node_index(&json!("notes_doc")).unwrap();
    assert_eq!(
        g.nodes()[doc].attributes.get("node_kind"),
        Some(&json!("page"))
    );
    assert_eq!(
        g.nodes()[doc].attributes.get("_origin"),
        Some(&json!("semantic"))
    );
    // A heading is never folded into a `_doc` twin.
    assert!(g.node_index(&json!("intro")).is_some());
}

/// Graphify 0.9.118 (e542dd22): `demote_docs` / `query_demote_docs` in the
/// project settings file, true or false.
#[test]
fn rc_file_reads_doc_demotion() {
    let dir = tempfile::tempdir().unwrap();
    let rc = dir.path().join(graphicle::rcfile::RC_FILENAME);
    std::fs::write(&rc, "demote_docs = false\nquery_demote_docs = yes\n").unwrap();
    let settings = graphicle::rcfile::load_rc_file(dir.path()).unwrap();
    assert_eq!(settings.demote_docs, Some(false));
    assert_eq!(settings.query_demote_docs, Some(true));
    std::fs::write(&rc, "demote_docs = maybe\n").unwrap();
    assert!(graphicle::rcfile::load_rc_file(dir.path()).is_err());
}

/// Graphify 0.9.106 (#5106): precomputed slices count as a whole file only
/// when they cover it without a gap.
#[test]
fn slice_coverage_must_be_complete() {
    use graphicle::file_slice::{FileSlice, is_complete_slice_coverage};
    let p = std::path::PathBuf::from("a.md");
    let a = FileSlice::new(p.clone(), 0, 50, 0, 2);
    let b = FileSlice::new(p.clone(), 50, 100, 1, 2);
    let gap = FileSlice::new(p.clone(), 60, 100, 1, 2);
    assert!(is_complete_slice_coverage(&[&a, &b], Some(100)));
    assert!(!is_complete_slice_coverage(&[&a, &gap], Some(100)));
    assert!(!is_complete_slice_coverage(&[&a], Some(100)));
    assert!(!is_complete_slice_coverage(&[&a, &b], None));
}

/// Graphify 0.9.120 (#5177): a graph reload runs outside the cache lock and
/// once per path. Callers racing on a first load all get the one build, and
/// a caller holding the previous context is answered after a change.
#[test]
fn concurrent_first_loads_share_one_build() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("graph.json");
    let write = |label: &str| {
        let data = json!({"directed": false, "multigraph": false, "graph": {},
            "nodes": [{"id": "a", "label": label, "source_file": "a.py"}],
            "links": []});
        std::fs::write(&path, data.to_string()).unwrap();
    };
    write("first");
    let cache = graphicle::serve::GraphContextCache::new(4);
    let contexts = std::thread::scope(|s| {
        let handles = (0..8)
            .map(|_| s.spawn(|| cache.load(&path, false).unwrap()))
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(
        contexts
            .iter()
            .all(|c| std::sync::Arc::ptr_eq(c, &contexts[0]))
    );
    std::thread::sleep(std::time::Duration::from_millis(20));
    write("second, longer");
    let reloaded = cache.load(&path, false).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&reloaded, &contexts[0]));
    assert_eq!(cache.cached_paths().len(), 1);
}
