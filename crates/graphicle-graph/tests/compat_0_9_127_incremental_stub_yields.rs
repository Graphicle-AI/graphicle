// Adapted from Graphify 0.9.127 (51dced00, #5768, #5723), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_incremental_stub_yields_to_added_file.py
//! A carried-over external stub must not outrank the real node a cold
//! build resolves to. `A.java` imports `app.util.B` before `B.java` exists,
//! so its import lands on an external stub `b`; once `B.java` is added, a
//! cold build resolves the endpoint through the alias index to
//! `src_app_util_b`, and an incremental build must do the same.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const IMPORTER: &[(&str, &str)] = &[(
    "src/app/A.java",
    "package app;\nimport app.util.B;\nclass A { int a() { return new B().b(); } }\n",
)];
const ADDED: &[(&str, &str)] = &[(
    "src/app/util/B.java",
    "package app.util;\npublic class B { public int b() { return 1; } }\n",
)];

fn cli(project: &Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

type Shape = (BTreeSet<String>, BTreeSet<(String, String, String)>);

fn shape(project: &Path) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| text(&n["id"]))
        .collect();
    let links = graph.get("links").or_else(|| graph.get("edges")).unwrap();
    let edges = links
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect();
    (nodes, edges)
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn triple(a: &str, b: &str, c: &str) -> (String, String, String) {
    (a.into(), b.into(), c.into())
}

/// `update` writes through build_from_json (clustered); `extract
/// --no-cluster` through the raw path (finalize_raw_graph_endpoints).
#[test]
fn java_import_of_added_class_matches_full_build() {
    for command in ["extract", "update"] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let incremental = base.join("incremental");
        write(&incremental, IMPORTER);
        cli(&incremental, command);
        assert!(
            shape(&incremental)
                .1
                .contains(&triple("src_app_a", "b", "imports")),
            "{command}: {:?}",
            shape(&incremental).1
        );
        write(&incremental, ADDED);
        cli(&incremental, command);

        let full = base.join("full");
        write(&full, IMPORTER);
        write(&full, ADDED);
        cli(&full, command);

        let (inc_nodes, inc_edges) = shape(&incremental);
        let (full_nodes, full_edges) = shape(&full);
        assert!(
            full_edges.contains(&triple("src_app_a", "src_app_util_b", "imports")),
            "{command}: {full_edges:?}"
        );
        assert_eq!(inc_edges, full_edges, "{command}");
        assert_eq!(inc_nodes, full_nodes, "{command}");
    }
}

fn stub(nid: &str) -> Value {
    json!({"id": nid, "label": nid, "file_type": "concept", "type": "external",
           "external": true, "source_file": ""})
}

fn extraction(stubs: &[&str], target: &str) -> Value {
    let mut nodes = vec![
        json!({"id": "src_app_a", "label": "A.java", "file_type": "code",
               "source_file": "src/app/A.java", "_origin": "ast"}),
        json!({"id": "src_app_util_b", "label": "B.java", "file_type": "code",
               "source_file": "src/app/util/B.java", "_origin": "ast"}),
    ];
    nodes.extend(stubs.iter().map(|s| stub(s)));
    json!({"nodes": nodes, "edges": [{"source": "src_app_a", "target": target,
        "relation": "imports", "confidence": "EXTRACTED", "source_file": "src/app/A.java"}]})
}

fn clustered(data: &mut Value) -> graphicle::graph::Graph {
    let mut diagnostics = graphicle::build::Diagnostics::default();
    graphicle::build_from_json(data, false, None, &mut diagnostics).unwrap()
}

fn raw(data: &Value) -> Value {
    let mut raw = json!({"nodes": data["nodes"], "links": data["edges"]});
    graphicle::build::finalize_raw_graph_endpoints(&mut raw);
    raw
}

fn raw_pairs(raw: &Value) -> Vec<(String, String)> {
    raw["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap_or("").to_string(),
                e["target"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn raw_ids(raw: &Value) -> BTreeSet<String> {
    raw["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["id"].as_str().map(str::to_string))
        .collect()
}

/// `b` is both a carried-over stub and the alias of `src_app_util_b`.
#[test]
fn carried_stub_yields_to_unique_alias_and_is_dropped() {
    let data = extraction(&["b"], "b");
    let graph = clustered(&mut data.clone());
    assert!(graph.number_of_edges(&json!("src_app_a"), &json!("src_app_util_b")) > 0);
    assert!(graph.node_index(&json!("b")).is_none());

    let raw = raw(&data);
    assert_eq!(
        raw_pairs(&raw),
        vec![("src_app_a".to_string(), "src_app_util_b".to_string())]
    );
    assert!(!raw_ids(&raw).contains("b"));
}

/// A genuinely external import keeps its stub: nothing else answers to it.
#[test]
fn carried_stub_without_an_alias_is_kept() {
    let data = extraction(&["org_lib_thing"], "org_lib_thing");
    let graph = clustered(&mut data.clone());
    assert!(graph.number_of_edges(&json!("src_app_a"), &json!("org_lib_thing")) > 0);

    let raw = raw(&data);
    assert_eq!(
        raw_pairs(&raw),
        vec![("src_app_a".to_string(), "org_lib_thing".to_string())]
    );
    assert!(raw_ids(&raw).contains("org_lib_thing"));
}
