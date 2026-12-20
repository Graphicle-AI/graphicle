// Adapted from Graphify 0.9.130 (5b64a67a, #5971), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_class_over_constructor.py
//! A class name resolves to the class, not also to the Java or C#
//! constructor sharing it; the constructors move one tier down. Two
//! same-named classes stay ambiguous, and a call-form query is unchanged.
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;

const JAVA: &str = "package demo;\npublic class Impl {\n    private final int n;\n    public Impl(int n) { this.n = n; }\n    public Impl() { this(0); }\n    public int get() { return n; }\n}\n";
const CS: &str = "public class Impl {\n    private readonly int _n;\n    public Impl(int n) { _n = n; }\n    public int Get() { return _n; }\n}\n";

fn graph(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (name, body) in files {
        let p = root.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    let r = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            ..Default::default()
        },
    )
    .unwrap();
    json!({"directed": true, "multigraph": false, "graph": {}, "nodes": r["nodes"], "links": r["edges"]})
}

fn serve(graph: &Value, action: &str, label: &str) -> Value {
    graphicle::dispatch(
        &json!({"operation": "serve", "action": action, "graph": graph, "label": label}),
    )
    .unwrap()
}

fn is_ctor(n: &Value) -> bool {
    n["metadata"]["kind"] == "constructor"
}

fn class_id(g: &Value) -> Value {
    g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == "Impl" && !is_ctor(n))
        .map(|n| n["id"].clone())
        .unwrap()
}

fn ctor_ids(g: &Value) -> Vec<Value> {
    g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| is_ctor(n))
        .map(|n| n["id"].clone())
        .collect()
}

#[test]
fn java_class_name_resolves_to_the_class() {
    let g = graph(&[("src/demo/Impl.java", JAVA)]);
    let cls = class_id(&g);
    assert!(!ctor_ids(&g).is_empty());
    for query in ["Impl", "src/demo/Impl.java::Impl", "Impl.java::Impl"] {
        assert_eq!(serve(&g, "resolve", query), json!([cls, null]), "{query}");
    }
}

#[test]
fn csharp_class_name_resolves_to_the_class() {
    // Upstream writes `Impl.cs` at the scan root. There the file node's id
    // is the bare stem `impl`, which a query `Impl` also matches exactly (by
    // id), so the lookup is refused before the constructor split; a folder
    // keeps the file id apart.
    let g = graph(&[("src/Impl.cs", CS)]);
    let cls = class_id(&g);
    assert!(!ctor_ids(&g).is_empty());
    assert_eq!(serve(&g, "resolve", "Impl"), json!([cls, null]));
    assert_eq!(serve(&g, "resolve", "Impl.cs::Impl"), json!([cls, null]));
}

#[test]
fn constructors_move_one_tier_down() {
    let g = graph(&[("src/demo/Impl.java", JAVA)]);
    let tiers = serve(&g, "find_tiers", "Impl");
    assert_eq!(tiers[1], json!([class_id(&g)]));
    let prefix: BTreeSet<String> = tiers[2]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.to_string())
        .collect();
    for ctor in ctor_ids(&g) {
        assert!(prefix.contains(&ctor.to_string()), "{ctor} in {prefix:?}");
    }
}

#[test]
fn same_named_classes_in_two_files_stay_ambiguous() {
    let body = JAVA.split_once('\n').unwrap().1;
    let a = format!("package a;\n{body}");
    let b = format!("package b;\n{body}");
    let g = graph(&[("a/Impl.java", &a), ("b/Impl.java", &b)]);
    let got = serve(&g, "resolve", "Impl");
    assert!(got[0].is_null(), "{got}");
    assert!(
        got[1]
            .as_str()
            .is_some_and(|m| m.contains("different files")),
        "{got}"
    );
}

/// `.Impl()` is written as the constructor call, so the class is not
/// preferred.
#[test]
fn call_form_query_is_unchanged() {
    let g = graph(&[("src/demo/Impl.java", JAVA)]);
    let tiers = serve(&g, "find_tiers", ".Impl()");
    let exact = tiers[1].as_array().unwrap();
    assert!(exact.contains(&class_id(&g)), "{tiers}");
    assert!(ctor_ids(&g).iter().any(|c| exact.contains(c)), "{tiers}");
}
