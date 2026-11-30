// Adapted from Graphify 0.9.112 (4a62bb09), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_pascal_base_class_resolution.py
//! A Pascal base class declared in a unit not named after it (`TXForm` in
//! `XFormP.pas`) is resolved to its declaration (#5280), so the hierarchy is
//! one tree and inherited calls resolve across files; a base class outside
//! the corpus keeps its stub.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;

const BASE: &str = "unit XFormP;\n\ninterface\n\ntype\n  TXForm = class(TForm)\n    procedure Refresh;\n  end;\n\nimplementation\n\nprocedure TXForm.Refresh;\nbegin\nend;\n\nend.\n";
const DERIVED: &str = "unit FillAkord;\n\ninterface\n\nuses XFormP;\n\ntype\n  TfrmFillAkord = class(TXForm)\n    procedure Load;\n  end;\n\nimplementation\n\nprocedure TfrmFillAkord.Load;\nbegin\n  Refresh;\nend;\n\nend.\n";

fn run() -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let files = [("XFormP.pas", BASE), ("FillAkord.pas", DERIVED)]
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<_>>();
    extract(
        &files,
        &ExtractOptions {
            cache_root: Some(root.join("graphify-out")),
            ..Default::default()
        },
    )
    .unwrap()
}

fn label_of<'a>(graph: &'a Value, id: &Value) -> &'a str {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == *id)
        .and_then(|n| n["label"].as_str())
        .unwrap_or("")
}

fn file_of<'a>(graph: &'a Value, id: &Value) -> &'a str {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == *id)
        .and_then(|n| n["source_file"].as_str())
        .unwrap_or("")
}

fn edge<'a>(graph: &'a Value, relation: &str, source: &str, target: &str) -> &'a Value {
    let bare = |label: &str| label.trim_start_matches('.').to_string();
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| {
            e["relation"] == relation
                && bare(label_of(graph, &e["source"])) == source
                && bare(label_of(graph, &e["target"])) == target
        })
        .unwrap_or_else(|| panic!("{relation} {source} -> {target}"))
}

fn declared(graph: &Value) -> BTreeSet<String> {
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "contains")
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn inherits_points_at_the_declaring_unit() {
    let graph = run();
    let e = edge(&graph, "inherits", "TfrmFillAkord", "TXForm");
    assert!(file_of(&graph, &e["target"]).ends_with("XFormP.pas"));
    assert!(declared(&graph).contains(e["target"].as_str().unwrap()));
}

#[test]
fn inherited_call_resolves_once_the_chain_is_repaired() {
    let graph = run();
    let e = edge(&graph, "calls", "Load()", "Refresh()");
    assert!(file_of(&graph, &e["target"]).ends_with("XFormP.pas"));
}

#[test]
fn external_base_class_keeps_its_stub() {
    let graph = run();
    let e = edge(&graph, "inherits", "TXForm", "TForm");
    assert!(!declared(&graph).contains(e["target"].as_str().unwrap()));
}
