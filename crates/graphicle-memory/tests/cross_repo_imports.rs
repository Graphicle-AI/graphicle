use graphicle_memory::graph::{
    ExportIndex, Graph, PackageManifest,
    cross_repo_imports::{
        EXTRACTED, ExportLookup, LinkReport, RELATION_SYMBOL, link, link_with_lookup, no_sources,
    },
    export_index,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn node(id: &str, label: &str, relpath: &str, extra: Value) -> Value {
    let mut node = json!({
        "id": id,
        "label": label,
        "source_file": relpath,
        "relpath": relpath,
        "stable_id": format!("sid:{id}"),
    });
    if let (Value::Object(map), Value::Object(more)) = (&mut node, extra) {
        map.extend(more);
    }
    node
}

fn external(id: &str, label: &str) -> Value {
    json!({
        "id": id,
        "label": label,
        "file_type": "concept",
        "type": "external",
        "external": true,
        "source_file": "",
    })
}

fn edge(source: &str, target: &str, relation: &str) -> Value {
    json!({
        "source": source,
        "target": target,
        "relation": relation,
        "confidence": "EXTRACTED",
    })
}

fn build_graph(nodes: Vec<Value>, edges: Vec<Value>) -> Graph {
    Graph::from_node_link(
        &json!({
            "directed": true,
            "multigraph": false,
            "graph": {},
            "nodes": nodes,
            "links": edges,
        }),
        "links",
    )
    .unwrap()
}

fn go_exporter() -> ExportIndex {
    let g = build_graph(
        vec![
            node("core_core", "core.go", "core/core.go", json!({})),
            node("core_process", "Process()", "core/core.go", json!({})),
            node("core_more", "More()", "core/core.go", json!({})),
        ],
        vec![],
    );
    let manifests = vec![PackageManifest::new(
        "go.mod",
        "module example.com/alib\n\ngo 1.22\n",
    )];
    export_index(&g, "repo-go-a", Some("ep-go-a"), &manifests)
}

#[test]
fn chained_capitalized_go_package_links_exported_symbol() {
    let exporter = go_exporter();
    let importer = build_graph(
        vec![
            node("cmd_main", "main.go", "cmd/main.go", json!({})),
            external(
                "go_pkg_example_com_alib_core",
                "go_pkg_example_com_alib_core",
            ),
        ],
        vec![edge(
            "cmd_main",
            "go_pkg_example_com_alib_core",
            "imports_from",
        )],
    );
    let manifests = vec![PackageManifest::new(
        "go.mod",
        "module example.com/bapp\n\ngo 1.22\n\nrequire example.com/alib v1.0.0\n",
    )];
    let mut sources = BTreeMap::new();
    sources.insert(
        "cmd/main.go".to_string(),
        "package main\n\nimport (\n\tPkg \"example.com/alib/core\"\n)\n\nfunc main() {\n\t_ = obj.Pkg.Process()\n}\n".to_string(),
    );
    let loader = |relpath: &str| sources.get(relpath).cloned();
    let lookup = ExportLookup::from_slice(std::slice::from_ref(&exporter));
    let report: LinkReport =
        link_with_lookup(&importer, "repo-go-b", None, &manifests, &lookup, &loader);
    assert!(
        report.unresolved.is_empty(),
        "unexpected unresolved imports: {:?}",
        report.unresolved
    );
    let edge = report
        .edges
        .iter()
        .find(|e| e.target.node_id == "core_process")
        .expect("chained obj.Pkg.Process() should resolve Pkg.Process");
    assert_eq!(edge.relation, RELATION_SYMBOL);
    assert_eq!(edge.confidence, EXTRACTED);
    assert_eq!(edge.symbol.as_deref(), Some("Process"));
}

#[test]
fn non_word_go_alias_links_exported_symbols_without_false_prefix_matches() {
    let exporter = go_exporter();
    let importer = build_graph(
        vec![
            node("cmd_main", "main.go", "cmd/main.go", json!({})),
            external(
                "go_pkg_example_com_alib_core",
                "go_pkg_example_com_alib_core",
            ),
        ],
        vec![edge(
            "cmd_main",
            "go_pkg_example_com_alib_core",
            "imports_from",
        )],
    );
    let manifests = vec![PackageManifest::new(
        "go.mod",
        "module example.com/bapp\n\ngo 1.22\n\nrequire example.com/alib v1.0.0\n",
    )];
    let mut sources = BTreeMap::new();
    sources.insert(
        "cmd/main.go".to_string(),
        "package main\n\nimport (\n\tα \"example.com/alib/core\"\n)\n\nfunc main() {\n\tα.Process()\n\t_ = obj.α.More()\n\txα.SpuriousMissing()\n}\n".to_string(),
    );
    let loader = |relpath: &str| sources.get(relpath).cloned();
    let report = link(
        &importer,
        "repo-go-b",
        None,
        &manifests,
        &[exporter],
        &loader,
    );
    assert!(
        report.unresolved.is_empty(),
        "spurious prefix match xα should be ignored: {:?}",
        report.unresolved
    );
    assert!(
        report
            .edges
            .iter()
            .any(|e| e.target.node_id == "core_process")
    );
    assert!(report.edges.iter().any(|e| e.target.node_id == "core_more"));
}

#[test]
fn export_lookup_recovers_only_matching_ecosystem_when_source_missing() {
    let go_exp = go_exporter();
    let py_g = build_graph(
        vec![
            node("alib_init", "__init__.py", "alib/__init__.py", json!({})),
            node("alib_core", "core.py", "alib/core.py", json!({})),
        ],
        vec![],
    );
    let py_exp = export_index(
        &py_g,
        "repo-py-a",
        None,
        &[PackageManifest::new(
            "pyproject.toml",
            "[project]\nname = \"alib\"\nversion = \"1.0.0\"\n",
        )],
    );

    let lookup = ExportLookup::from_refs(vec![&go_exp, &py_exp]);
    // Importer has no source text and references both a Go stub and a Python stub.
    let importer = build_graph(
        vec![
            node("cmd_main", "main.go", "cmd/main.go", json!({})),
            node("app_py", "app.py", "app.py", json!({})),
            external(
                "go_pkg_example_com_alib_core",
                "go_pkg_example_com_alib_core",
            ),
            external("alib_core", "alib_core"),
        ],
        vec![
            edge("cmd_main", "go_pkg_example_com_alib_core", "imports_from"),
            edge("app_py", "alib_core", "imports_from"),
        ],
    );

    let report = link_with_lookup(&importer, "repo-mix", None, &[], &lookup, &no_sources);
    assert_eq!(report.edges.len(), 2, "{:?}", report.edges);
    assert!(
        report
            .edges
            .iter()
            .any(|e| e.target.repo == "repo-go-a" && e.target.node_id == "core_core")
    );
    assert!(
        report
            .edges
            .iter()
            .any(|e| e.target.repo == "repo-py-a" && e.target.node_id == "alib_core")
    );
}
