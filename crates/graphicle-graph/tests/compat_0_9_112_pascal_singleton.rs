// Adapted from Graphify 0.9.112 (20b6351c), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_pascal_singleton_resolution.py
//! A Pascal call through a global object variable (`DM.OpenPeriod`) reaches
//! the method of the variable's class (#3101); a field, a local, an array
//! global, `Self` or a unit not named in `uses` gives no such call.
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const DATA: &str = "unit Data;\n\ninterface\n\ntype\n  TDM = class(TDataModule)\n    procedure OpenPeriod;\n    procedure Shared;\n    procedure Calc(Year: Integer);\n  end;\n\n  TBase = class(TObject)\n    procedure Inherited_Only;\n  end;\n\n  TDerived = class(TBase)\n    procedure Own;\n  end;\n\nvar\n  DM: TDM = nil;\n  Derived: TDerived = nil;\n  Sizes: array[1..12] of TDM;\n\nimplementation\n\nprocedure TDM.OpenPeriod;\nbegin\nend;\n\nprocedure TDM.Shared;\nbegin\nend;\n\nprocedure TDM.Calc(Year: Integer);\nbegin\nend;\n\nprocedure TBase.Inherited_Only;\nbegin\nend;\n\nprocedure TDerived.Own;\nbegin\nend;\n\nend.\n";
const CALLER: &str = "unit Caller;\n\ninterface\n\nuses Data;\n\ntype\n  TCallerForm = class(TForm)\n    Query: TDM;\n    procedure Run;\n    procedure Shared;\n  end;\n\nvar\n  Query: TDM = nil;\n\nimplementation\n\nprocedure TCallerForm.Run;\nvar\n  Local: TDM;\nbegin\n  DM.OpenPeriod;\n  DM.Calc(2026);\n  DM.Shared;\n  Derived.Inherited_Only;\n  Query.OpenPeriod;\n  Local.OpenPeriod;\n  Sizes.OpenPeriod;\n  Self.Shared;\nend;\n\nprocedure TCallerForm.Shared;\nbegin\nend;\n\nend.\n";
const STRANGER: &str = "unit Stranger;\n\ninterface\n\ntype\n  TStranger = class(TObject)\n    procedure Run;\n  end;\n\nimplementation\n\nprocedure TStranger.Run;\nbegin\n  DM.OpenPeriod;\nend;\n\nend.\n";

fn write(root: &Path, name: &str, body: &str) -> PathBuf {
    let path = root.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn graph(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| write(&root, name, body))
        .collect::<Vec<_>>();
    extract(
        &paths,
        &ExtractOptions {
            cache_root: Some(root.join("graphify-out")),
            ..Default::default()
        },
    )
    .unwrap()
}

fn base(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

/// `(caller file, caller label, callee label, callee file)` per call edge.
fn calls(graph: &Value) -> BTreeSet<(String, String, String, String)> {
    let nodes = graph["nodes"].as_array().unwrap();
    let find = |id: &Value| nodes.iter().find(|n| n["id"] == *id);
    let label = |id: &Value| {
        find(id)
            .and_then(|n| n["label"].as_str())
            .unwrap_or("")
            .trim_start_matches('.')
            .to_string()
    };
    let file = |id: &Value| {
        base(
            find(id)
                .and_then(|n| n["source_file"].as_str())
                .unwrap_or(""),
        )
    };
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                file(&e["source"]),
                label(&e["source"]),
                label(&e["target"]),
                file(&e["target"]),
            )
        })
        .collect()
}

fn call(a: &str, b: &str, c: &str, d: &str) -> (String, String, String, String) {
    (a.into(), b.into(), c.into(), d.into())
}

fn single(name: &str, body: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    graphicle::extractors::pascal::extract(&write(&root, name, body)).unwrap()
}

#[test]
fn calls_through_a_global_reach_the_method() {
    let calls = calls(&graph(&[("Data.pas", DATA), ("Caller.pas", CALLER)]));
    for callee in ["Calc()", "OpenPeriod()", "Shared()", "Inherited_Only()"] {
        assert!(
            calls.contains(&call("Caller.pas", "Run()", callee, "Data.pas")),
            "{callee} {calls:?}"
        );
    }
    // Not the caller's own same-named method.
    assert!(!calls.contains(&call("Caller.pas", "Run()", "Shared()", "Caller.pas")));
    // Shadowed and array qualifiers give nothing: one OpenPeriod call only.
    let reaching = calls
        .iter()
        .filter(|c| c.2 == "OpenPeriod()")
        .collect::<Vec<_>>();
    assert_eq!(
        reaching,
        [&call("Caller.pas", "Run()", "OpenPeriod()", "Data.pas")]
    );
}

#[test]
fn extractor_withholds_shadowed_and_self_qualifiers() {
    let result = single("Caller.pas", CALLER);
    let qualifiers = result["raw_calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["qualifier"].as_str())
        .collect::<Vec<_>>();
    assert!(qualifiers.contains(&"dm"));
    for name in ["local", "query", "self"] {
        assert!(!qualifiers.contains(&name), "{name}");
    }
    let data = single("Data.pas", DATA);
    assert_eq!(data["global_vars"]["dm"], "tdm");
    assert!(data["global_vars"].get("sizes").is_none());
}

#[test]
fn global_is_invisible_without_a_uses_clause() {
    let calls = calls(&graph(&[
        ("Data.pas", DATA),
        ("Caller.pas", CALLER),
        ("Stranger.pas", STRANGER),
    ]));
    assert!(!calls.iter().any(|c| c.0 == "Stranger.pas"));
    assert!(calls.contains(&call("Caller.pas", "Run()", "OpenPeriod()", "Data.pas")));
}

#[test]
fn added_edges_are_extracted_calls_with_a_location() {
    let graph = graph(&[("Data.pas", DATA), ("Caller.pas", CALLER)]);
    let added = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["context"] == "global object call")
        .collect::<Vec<_>>();
    assert!(!added.is_empty());
    for e in added {
        assert_eq!(e["relation"], "calls");
        assert_eq!(e["confidence"], "EXTRACTED");
        assert!(e["source_location"].as_str().is_some_and(|l| !l.is_empty()));
        assert!(e["source_file"].as_str().unwrap().ends_with("Caller.pas"));
    }
}

fn corpus() -> (Vec<Value>, Vec<Value>) {
    let nodes = vec![
        json!({"id": "datamodules_shared_pas", "label": "Shared.pas", "source_file": "DataModules/Shared.pas"}),
        json!({"id": "shared_tshareddm", "label": "TSharedDM", "source_file": "DataModules/Shared.pas"}),
        json!({"id": "shared_loadperiod", "label": "LoadPeriod()", "source_file": "DataModules/Shared.pas"}),
        json!({"id": "projects_app_appform_pas", "label": "AppForm.pas", "source_file": "Projects/App/AppForm.pas"}),
        json!({"id": "appform_tappform", "label": "TAppForm", "source_file": "Projects/App/AppForm.pas"}),
        json!({"id": "appform_go", "label": "Go()", "source_file": "Projects/App/AppForm.pas"}),
    ];
    let edges = vec![
        json!({"source": "datamodules_shared_pas", "target": "shared_tshareddm", "relation": "contains"}),
        json!({"source": "shared_tshareddm", "target": "shared_loadperiod", "relation": "method"}),
        json!({"source": "projects_app_appform_pas", "target": "appform_tappform", "relation": "contains"}),
        json!({"source": "appform_tappform", "target": "appform_go", "relation": "method"}),
        json!({"source": "projects_app_appform_pas", "target": "shared", "relation": "imports"}),
    ];
    (nodes, edges)
}

fn per_file(prefix: &str) -> Vec<Value> {
    vec![
        json!({"nodes": [{"id": "datamodules_shared_pas", "label": "Shared.pas",
                "source_file": format!("{prefix}\\DataModules\\Shared.pas")}],
               "edges": [], "raw_calls": [], "global_vars": {"shareddm": "tshareddm"}}),
        json!({"nodes": [{"id": "projects_app_appform_pas", "label": "AppForm.pas",
                "source_file": format!("{prefix}\\Projects\\App\\AppForm.pas")}],
               "edges": [],
               "raw_calls": [{"source_file": format!("{prefix}\\Projects\\App\\AppForm.pas"),
                              "source_location": "L15", "caller_nid": "appform_go",
                              "callee": "loadperiod", "qualifier": "shareddm"}],
               "global_vars": {}}),
    ]
}

fn resolve(per_file: &[Value], nodes: &[Value], edges: &mut Vec<Value>) -> Vec<Value> {
    graphicle::pascal_singleton_resolution::resolve_pascal_singleton_calls(per_file, nodes, edges)
        .unwrap();
    edges
        .iter()
        .filter(|e| e["relation"] == "calls")
        .cloned()
        .collect()
}

#[test]
fn uses_resolves_to_a_unit_with_no_node_and_absolute_paths_match() {
    for prefix in ["C:\\proj", "D:\\elsewhere"] {
        let (nodes, mut edges) = corpus();
        let added = resolve(&per_file(prefix), &nodes, &mut edges);
        assert_eq!(added.len(), 1, "{prefix}");
        assert_eq!(added[0]["source"], "appform_go");
        assert_eq!(added[0]["target"], "shared_loadperiod");
    }
}

#[test]
fn no_uses_clause_means_no_edge() {
    let (nodes, edges) = corpus();
    let mut edges = edges
        .into_iter()
        .filter(|e| e["relation"] != "imports")
        .collect::<Vec<_>>();
    assert!(resolve(&per_file("C:\\proj"), &nodes, &mut edges).is_empty());
}
