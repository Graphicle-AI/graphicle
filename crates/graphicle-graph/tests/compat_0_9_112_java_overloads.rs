// Adapted from Graphify 0.9.112 (62ac0521, bdb94c2f, 4e8a6306, ed8646da),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_java_overloads.py
//! Java overloads get a node each, and calls pick theirs by argument count
//! (#5251). The first declared overload keeps the plain id; each other
//! signature (erased, type variables replaced by their bounds) gets a
//! salted one. When the count fits several overloads or none, the first
//! declared stands for the name.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const SVC: &str = "class Svc {\n  void run(String s) { helperOne(); }\n  void run(int i) { helperTwo(); }\n  void run(String s, int i) { helperThree(); }\n  void helperOne() {}\n  void helperTwo() {}\n  void helperThree() {}\n}\n";
const ARITY: &str = "class Greeter {\n  String greet() { return greet(\"a\"); }\n  String greet(String name) { return greet(name, 1); }\n  String greet(String name, int times) { return name; }\n}\n";
const CALLER: &str = "class Caller {\n  void one(Svc svc) { svc.run(\"x\"); }\n  void two(Svc svc) { svc.run(\"x\", 1); }\n}\n";

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            p
        })
        .collect::<Vec<_>>();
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

/// Nodes labelled `label` with a source file, by source location.
fn methods(r: &Value, label: &str) -> BTreeMap<String, Value> {
    r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["label"] == label && n["source_file"].as_str().is_some_and(|f| !f.is_empty()))
        .map(|n| {
            (
                n["source_location"].as_str().unwrap().to_string(),
                n.clone(),
            )
        })
        .collect()
}

fn id(n: &Value) -> String {
    n["id"].as_str().unwrap().to_string()
}

fn by_label(r: &Value, label: &str) -> String {
    id(r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && n["source_file"].as_str().is_some_and(|f| !f.is_empty()))
        .unwrap_or_else(|| panic!("{label}")))
}

fn calls(r: &Value) -> BTreeSet<(String, String)> {
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn has(r: &Value, a: &str, b: &str) -> bool {
    calls(r).contains(&(a.to_string(), b.to_string()))
}

#[test]
fn each_overload_is_its_own_node_and_keeps_its_calls() {
    let r = run(&[("Svc.java", SVC)]);
    let runs = methods(&r, ".run()");
    assert_eq!(runs.keys().cloned().collect::<Vec<_>>(), ["L2", "L3", "L4"]);
    assert_eq!(runs.values().map(id).collect::<BTreeSet<_>>().len(), 3);
    let plain = id(&runs["L2"]);
    assert!(plain.ends_with("svc_run"), "{plain}");
    assert!(id(&runs["L3"]).starts_with(&format!("{plain}_")));
    assert_eq!(runs["L2"]["metadata"]["arity"], 1);
    assert_eq!(runs["L4"]["metadata"]["arity"], 2);
    assert_eq!(runs["L2"]["metadata"]["signature"], "String");
    assert_eq!(runs["L3"]["metadata"]["signature"], "int");
    assert_eq!(runs["L4"]["metadata"]["signature"], "String,int");
    assert!(has(&r, &id(&runs["L2"]), &by_label(&r, ".helperOne()")));
    assert!(has(&r, &id(&runs["L3"]), &by_label(&r, ".helperTwo()")));
    assert!(has(&r, &id(&runs["L4"]), &by_label(&r, ".helperThree()")));
    assert!(by_label(&r, ".helperOne()").ends_with("svc_helperone"));
}

#[test]
fn calls_bind_by_argument_count() {
    let r = run(&[("Greeter.java", ARITY)]);
    let g = methods(&r, ".greet()");
    assert!(has(&r, &id(&g["L2"]), &id(&g["L3"])));
    assert!(has(&r, &id(&g["L3"]), &id(&g["L4"])));
    assert!(!has(&r, &id(&g["L2"]), &id(&g["L4"])));

    let r = run(&[("Svc.java", SVC), ("Caller.java", CALLER)]);
    let runs = methods(&r, ".run()");
    let (one, two) = (by_label(&r, ".one()"), by_label(&r, ".two()"));
    assert!(has(&r, &two, &id(&runs["L4"])));
    assert!(!has(&r, &two, &id(&runs["L2"])));
    // `run("x")` fits run(String) and run(int): the first declared.
    assert!(has(&r, &one, &id(&runs["L2"])));
}

#[test]
fn varargs_and_ambiguous_calls() {
    let r = run(&[(
        "V.java",
        "class V {\n  void log(String fmt, Object... args) {}\n  void log(String a) {}\n  void use() { log(\"a\", 1, 2); }\n}\n",
    )]);
    let logs = methods(&r, ".log()");
    assert!(has(&r, &by_label(&r, ".use()"), &id(&logs["L2"])));
    assert_eq!(logs["L2"]["metadata"]["variadic"], true);

    let r = run(&[
        (
            "Runner.java",
            "class Runner {\n  void run() {}\n  void run(String s) {}\n  void run(int i) {}\n}\n",
        ),
        (
            "Use.java",
            "class Use {\n  void go(Runner r) { r.run(\"x\"); }\n}\n",
        ),
    ]);
    let runs = methods(&r, ".run()");
    let go = by_label(&r, ".go()");
    // `run(String)` and `run(int)` both fit one argument: the first declared
    // of those, never `run()`, which cannot take an argument (Graphify
    // 0.9.130, #5968; it was `run()` before).
    assert!(has(&r, &go, &id(&runs["L3"])));
    assert!(!has(&r, &go, &id(&runs["L2"])));
    assert!(!has(&r, &go, &id(&runs["L4"])));
}

#[test]
fn chained_call_through_an_overloaded_method_keeps_its_edge() {
    let r = run(&[
        (
            "Factory.java",
            "class Product { void ship() {} }\nclass Factory {\n  static Product make() { return null; }\n  static Product make(int n) { return null; }\n}\n",
        ),
        (
            "Shop.java",
            "class Shop {\n  void one() { Factory.make(1).ship(); }\n  void none() { Factory.make().ship(); }\n}\n",
        ),
    ]);
    let ship = by_label(&r, ".ship()");
    assert!(has(&r, &by_label(&r, ".one()"), &ship));
    assert!(has(&r, &by_label(&r, ".none()"), &ship));
}

#[test]
fn signatures_erase_generics_and_type_variables() {
    let r = run(&[(
        "G.java",
        "import java.util.List;\nclass G {\n  void put(List<String> xs) {}\n  void put(List<Integer> xs, int n) {}\n}\n",
    )]);
    let puts = methods(&r, ".put()");
    assert_eq!(puts["L3"]["metadata"]["signature"], "List");
    assert_eq!(puts["L4"]["metadata"]["signature"], "List,int");

    let r = run(&[(
        "G.java",
        "class G {\n  <T extends Number> void run(T x) { a(); }\n  <T extends CharSequence> void run(T x) { b(); }\n  void a() {}\n  void b() {}\n}\n",
    )]);
    let runs = methods(&r, ".run()");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs["L2"]["metadata"]["signature"], "Number");
    assert_eq!(runs["L3"]["metadata"]["signature"], "CharSequence");
    assert!(has(&r, &id(&runs["L2"]), &by_label(&r, ".a()")));
    assert!(has(&r, &id(&runs["L3"]), &by_label(&r, ".b()")));

    let r = run(&[(
        "Box.java",
        "class Box<B extends Number> {\n  <T extends Number & Comparable<T>> void m(T x, B b, T[] ys, T... zs) {}\n  <U> void f(U u) {}\n  <A, C extends A> void g(C c) {}\n}\n",
    )]);
    assert_eq!(
        methods(&r, ".m()")["L2"]["metadata"]["signature"],
        "Number,Number,Number[],Number..."
    );
    assert_eq!(methods(&r, ".f()")["L3"]["metadata"]["signature"], "Object");
    assert_eq!(methods(&r, ".g()")["L4"]["metadata"]["signature"], "Object");

    let r = run(&[(
        "G.java",
        "class G<T extends Number, U extends T> {\n  <T extends CharSequence> void run(U x) { a(); }\n  void run(CharSequence x) { b(); }\n  void a() {}\n  void b() {}\n}\n",
    )]);
    let runs = methods(&r, ".run()");
    assert_eq!(runs["L2"]["metadata"]["signature"], "Number");
    assert_eq!(runs["L3"]["metadata"]["signature"], "CharSequence");

    let r = run(&[(
        "H.java",
        "class H {\n  <A extends B, B extends Number> void m(A a) {}\n}\n",
    )]);
    assert_eq!(methods(&r, ".m()")["L2"]["metadata"]["signature"], "Number");
}

#[test]
fn bare_kotlin_call_to_an_overloaded_java_method_keeps_its_edge() {
    let r = run(&[
        (
            "p/Base.java",
            "package p;\npublic class Base {\n  public void run(String s) {}\n  public void run(int a, int b) {}\n}\n",
        ),
        (
            "q/Sub.kt",
            "package q\nimport p.Base\nclass Sub : Base() {\n  fun go() { run(\"x\") }\n}\n",
        ),
    ]);
    let runs = methods(&r, ".run()");
    assert!(has(&r, &by_label(&r, ".go()"), &id(&runs["L3"])));
}

// --- affected: an override has the overridden member's shape -------------
// test_affected_overrides.py (bdb94c2f, 91e22e4c)

fn affected(nodes: Value, links: Value, seed: &str) -> BTreeSet<String> {
    let data = serde_json::json!({"directed": true, "multigraph": false, "graph": {},
        "nodes": nodes, "links": links});
    let g = graphicle::paths::load_node_link_graph(&data).unwrap();
    let relations: Vec<String> = graphicle::affected::DEFAULT_AFFECTED_RELATIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    graphicle::affected::affected_nodes(&g, seed, &relations, 2)
        .unwrap()
        .into_iter()
        .map(|h| h.node_id)
        .collect()
}

fn method(id: &str, file: &str, meta: Value) -> Value {
    serde_json::json!({"id": id, "label": ".run()", "source_file": file, "metadata": meta})
}

/// `Api` declares `run(a)` and `run(b)`; `Impl implements Api` declares
/// `run(c)`; `x` calls `Api.run(a)` and `y` calls `Api.run(b)`.
fn overrides(a: Value, b: Value, c: Value) -> BTreeSet<String> {
    let nodes = serde_json::json!([
        {"id": "api", "label": "Api", "source_file": "Api.java"},
        {"id": "impl", "label": "Impl", "source_file": "Impl.java"},
        method("api_run", "Api.java", a),
        method("api_run_b", "Api.java", b),
        method("impl_run", "Impl.java", c),
        {"id": "x", "label": ".x()", "source_file": "X.java"},
        {"id": "y", "label": ".y()", "source_file": "Y.java"},
    ]);
    let links = serde_json::json!([
        {"source": "api", "target": "api_run", "relation": "method"},
        {"source": "api", "target": "api_run_b", "relation": "method"},
        {"source": "impl", "target": "impl_run", "relation": "method"},
        {"source": "impl", "target": "api", "relation": "implements"},
        {"source": "x", "target": "api_run", "relation": "calls"},
        {"source": "y", "target": "api_run_b", "relation": "calls"},
    ]);
    affected(nodes, links, "impl_run")
}

#[test]
fn affected_overloads_of_another_arity_are_not_overridden() {
    let zero = serde_json::json!({"arity": 0, "signature": ""});
    let int = serde_json::json!({"arity": 1, "signature": "int"});
    let hits = overrides(zero.clone(), int.clone(), int);
    assert!(hits.contains("y") && !hits.contains("x"), "{hits:?}");
    let hits = overrides(
        zero.clone(),
        serde_json::json!({"arity": 1, "signature": "int"}),
        zero,
    );
    assert!(hits.contains("x") && !hits.contains("y"), "{hits:?}");
}

#[test]
fn affected_generic_and_primitive_parameters() {
    // `save(T)` and `save(String)` are both overridden by `save(String)`.
    let hits = overrides(
        serde_json::json!({"arity": 1, "signature": "T"}),
        serde_json::json!({"arity": 1, "signature": "String"}),
        serde_json::json!({"arity": 1, "signature": "String"}),
    );
    assert!(hits.contains("x") && hits.contains("y"), "{hits:?}");
    // A primitive parameter never overrides a reference one.
    let hits = overrides(
        serde_json::json!({"arity": 1, "signature": "int"}),
        serde_json::json!({"arity": 1, "signature": "String"}),
        serde_json::json!({"arity": 1, "signature": "String"}),
    );
    assert!(!hits.contains("x") && hits.contains("y"), "{hits:?}");
    // `run(String...)` overrides `run(String[])`, not `run()`.
    let hits = overrides(
        serde_json::json!({"arity": 0, "signature": ""}),
        serde_json::json!({"arity": 1, "signature": "String[]"}),
        serde_json::json!({"arity": 1, "signature": "String...", "variadic": true, "min_arity": 0}),
    );
    assert!(!hits.contains("x") && hits.contains("y"), "{hits:?}");
}
