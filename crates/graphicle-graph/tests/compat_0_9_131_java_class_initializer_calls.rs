// Adapted from Graphify 0.9.131 (c5c0be66, #6132), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_class_initializer_calls.py
//! Calls in Java code that runs when a class is set up belong to the class:
//! field initializers, `static { }` and instance `{ }` blocks, enum
//! constant arguments and interface constants, with the class's fields and
//! their own locals typing member-call receivers. A lambda's parameters and
//! a nested type body's fields are in scope only inside them.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const HELPER: &str = "package p;\npublic class Helper {\n  public int make() { return 1; }\n  public int run() { return 1; }\n}\n";
const OTHER: &str = "package p;\npublic class Other {\n  public int run() { return 2; }\n}\n";
const BASE: &str = "package p;\npublic class Base {\n  protected Helper inh = new Helper();\n}\n";
const SINK: &str = "package p;\npublic interface Sink {\n  void on(Other o);\n}\n";

type Calls = BTreeSet<(String, String, String)>;

fn calls(files: &[(&str, &str)]) -> Calls {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut all: Vec<(&str, &str)> = vec![("Helper.java", HELPER), ("Other.java", OTHER)];
    all.extend_from_slice(files);
    let paths: Vec<_> = all
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    let nodes: BTreeMap<&str, &Value> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    let where_ = |id: &str| {
        let n = nodes[id];
        let file = n["source_file"].as_str().unwrap_or("").replace('\\', "/");
        let name = file.rsplit('/').next().unwrap_or("").to_string();
        format!("{name}:{}", n["label"].as_str().unwrap_or(""))
    };
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                nodes[e["source"].as_str().unwrap()]["label"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
                where_(e["target"].as_str().unwrap()),
                e["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn pairs(calls: &Calls) -> BTreeSet<(String, String)> {
    calls
        .iter()
        .map(|(a, b, _)| (a.clone(), b.clone()))
        .collect()
}

fn has(calls: &Calls, a: &str, b: &str) -> bool {
    pairs(calls).contains(&(a.to_string(), b.to_string()))
}

const SETUP: &str = "package p;
public class A {
  static int fromField() { return 1; }
  static int fromStatic() { return 1; }
  static int fromStaticBlock() { return 1; }
  static int fromInstanceBlock() { return 1; }
  static int fromLambda() { return 1; }
  int field = fromField();
  static int counter = fromStatic();
  static { fromStaticBlock(); }
  { fromInstanceBlock(); }
  Runnable task = () -> fromLambda();
}
";

#[test]
fn setup_code_calls_belong_to_the_class() {
    let calls = calls(&[("A.java", SETUP)]);
    for (callee, line) in [
        ("fromField", 8),
        ("fromStatic", 9),
        ("fromStaticBlock", 10),
        ("fromInstanceBlock", 11),
        ("fromLambda", 12),
    ] {
        let want = (
            "A".to_string(),
            format!("A.java:.{callee}()"),
            format!("L{line}"),
        );
        assert!(calls.contains(&want), "{want:?} in {calls:?}");
    }
}

#[test]
fn a_field_typed_receiver_resolves_across_files() {
    let calls = calls(&[(
        "A.java",
        "package p;\npublic class A {\n  Helper h = new Helper();\n  int v = h.make();\n}\n",
    )]);
    assert!(has(&calls, "A", "Helper.java:.make()"), "{calls:?}");
}

#[test]
fn an_inherited_field_receiver_resolves() {
    let calls = calls(&[
        ("Base.java", BASE),
        (
            "A.java",
            "package p;\npublic class A extends Base {\n  int g = inh.make();\n}\n",
        ),
    ]);
    assert!(has(&calls, "A", "Helper.java:.make()"), "{calls:?}");
}

#[test]
fn a_block_local_shadows_a_field_of_another_type() {
    let calls = calls(&[(
        "A.java",
        "package p;\npublic class A {\n  static Helper h = new Helper();\n  static { Other h = new Other(); h.run(); }\n}\n",
    )]);
    assert!(!has(&calls, "A", "Helper.java:.run()"), "{calls:?}");
}

#[test]
fn a_block_local_types_its_receiver() {
    let calls = calls(&[(
        "A.java",
        "package p;\npublic class A {\n  static { Other o = new Other(); o.run(); }\n}\n",
    )]);
    assert!(has(&calls, "A", "Other.java:.run()"), "{calls:?}");
}

#[test]
fn a_lambda_parameter_shadows_a_field() {
    let calls = calls(&[(
        "A.java",
        "package p;\nimport java.util.function.Function;\npublic class A {\n  Helper h = new Helper();\n  Function<Other, Integer> f = h -> h.run();\n}\n",
    )]);
    assert!(!has(&calls, "A", "Helper.java:.run()"), "{calls:?}");
}

#[test]
fn an_untyped_receiver_does_not_bind_to_a_same_named_method() {
    let calls = calls(&[(
        "A.java",
        "package p;\nimport java.util.List;\npublic class A {\n  int size() { return 0; }\n  List<String> xs = List.of(\"a\");\n  int n = xs.size();\n}\n",
    )]);
    assert!(!has(&calls, "A", "A.java:.size()"), "{calls:?}");
}

#[test]
fn a_nested_class_initializer_belongs_to_the_nested_class() {
    let calls = calls(&[(
        "A.java",
        "package p;\npublic class A {\n  static int load() { return 1; }\n  static class N { int z = load(); }\n}\n",
    )]);
    assert!(has(&calls, "N", "A.java:.load()"), "{calls:?}");
    assert!(!has(&calls, "A", "A.java:.load()"), "{calls:?}");
}

#[test]
fn enum_constant_arguments_belong_to_the_enum() {
    let calls = calls(&[(
        "E.java",
        "package p;\npublic enum E {\n  RED(load()), BLUE(load()) { int m() { return 0; } };\n  static int load() { return 1; }\n  E(int v) {}\n}\n",
    )]);
    assert!(has(&calls, "E", "E.java:.load()"), "{calls:?}");
}

#[test]
fn an_interface_constant_belongs_to_the_interface() {
    let calls = calls(&[(
        "I.java",
        "package p;\npublic interface I {\n  static int load() { return 1; }\n  int X = load();\n}\n",
    )]);
    assert!(has(&calls, "I", "I.java:.load()"), "{calls:?}");
}

#[test]
fn a_block_local_is_not_an_inherited_field() {
    let calls = calls(&[
        ("Base.java", BASE),
        (
            "A.java",
            "package p;\nimport java.util.List;\npublic class A extends Base {\n  static { List.of(new Other()).forEach(inh -> inh.run()); }\n}\n",
        ),
    ]);
    assert!(!has(&calls, "A", "Helper.java:.run()"), "{calls:?}");
}

#[test]
fn a_class_declared_in_a_block_keeps_its_methods() {
    let calls = calls(&[(
        "A.java",
        "package p;\npublic class A {\n  static Runnable hook;\n  static int setUp() { return 1; }\n  static {\n    setUp();\n    hook = new Runnable() {\n      public void run() { new Helper().make(); }\n    };\n  }\n}\n",
    )]);
    assert!(has(&calls, "A", "A.java:.setUp()"), "{calls:?}");
    assert!(has(&calls, "run()", "Helper.java:.make()"), "{calls:?}");
    assert!(!has(&calls, "A", "Helper.java:.make()"), "{calls:?}");
}

#[test]
fn an_anonymous_class_body_is_not_counted_twice() {
    let calls = calls(&[(
        "A.java",
        "package p;\nimport java.util.HashMap;\npublic class A {\n  static int other() { return 1; }\n  void meth() {\n    new HashMap<String, Integer>() {{ put(\"b\", other()); }};\n    new Runnable() { int z = other(); public void run() {} };\n  }\n}\n",
    )]);
    assert!(has(&calls, ".meth()", "A.java:.other()"), "{calls:?}");
    let sources: BTreeSet<String> = pairs(&calls)
        .into_iter()
        .filter(|(_, b)| b == "A.java:.other()")
        .map(|(a, _)| a)
        .collect();
    assert_eq!(
        sources,
        BTreeSet::from([".meth()".to_string()]),
        "{calls:?}"
    );
}

#[test]
fn one_initializers_local_does_not_hide_an_inherited_field_in_another() {
    let calls = calls(&[
        ("Base.java", BASE),
        (
            "A.java",
            "package p;\npublic class A extends Base {\n  static { Other inh = new Other(); inh.run(); }\n  int g = inh.make();\n}\n",
        ),
    ]);
    assert!(has(&calls, "A", "Helper.java:.make()"), "{calls:?}");
    assert!(has(&calls, "A", "Other.java:.run()"), "{calls:?}");
    assert!(!has(&calls, "A", "Helper.java:.run()"), "{calls:?}");
}

fn targets(calls: &Calls) -> BTreeSet<String> {
    pairs(calls).into_iter().map(|(_, b)| b).collect()
}

#[test]
fn a_nested_methods_parameter_does_not_hide_an_inherited_field() {
    for scope in [
        "  int g = use(new Sink() { public void on(Other inh) {} }, inh.make());\n",
        "  int m() { return use(new Sink() { public void on(Other inh) {} }, inh.make()); }\n",
    ] {
        let a = format!(
            "package p;\npublic class A extends Base {{\n  static int use(Sink s, int v) {{ return v; }}\n{scope}}}\n"
        );
        let calls = calls(&[
            ("Base.java", BASE),
            ("Sink.java", SINK),
            ("A.java", a.as_str()),
        ]);
        assert!(
            targets(&calls).contains("Helper.java:.make()"),
            "{scope}: {calls:?}"
        );
    }
}

#[test]
fn a_nested_methods_own_parameter_is_never_the_inherited_field() {
    for scope in [
        "  Sink s = new Sink() { public void on(Other inh) { inh.run(); } };\n",
        "  void m() { new Sink() { public void on(Other inh) { inh.run(); } }; }\n",
        "  void m() { class L { void on(Other inh) { inh.run(); } } }\n",
        "  static { new Sink() { public void on(Other inh) { inh.run(); } }; }\n",
    ] {
        let a = format!("package p;\npublic class A extends Base {{\n{scope}}}\n");
        let calls = calls(&[
            ("Base.java", BASE),
            ("Sink.java", SINK),
            ("A.java", a.as_str()),
        ]);
        assert!(
            !targets(&calls).contains("Helper.java:.run()"),
            "{scope}: {calls:?}"
        );
    }
}

#[test]
fn a_compact_constructor_walked_in_place_keeps_its_locals() {
    for scope in [
        "  void m() { record R(int x) { R { Other inh = new Other(); inh.run(); } } }\n",
        "  static { record R(int x) { R { Other inh = new Other(); inh.run(); } } }\n",
    ] {
        let a = format!("package p;\npublic class A extends Base {{\n{scope}}}\n");
        let calls = calls(&[("Base.java", BASE), ("A.java", a.as_str())]);
        assert!(
            !targets(&calls).contains("Helper.java:.run()"),
            "{scope}: {calls:?}"
        );
    }
}

const USE: &str = "  static int use(Object o, int v) { return v; }\n  static int use(java.util.function.IntUnaryOperator f, int v) { return v; }\n";

#[test]
fn a_name_scoped_to_a_subtree_does_not_hide_an_inherited_field_outside_it() {
    for scope in [
        "  int g = use(new Object() { Other inh = new Other(); }, inh.make());\n",
        "  int m() { return use(new Object() { Other inh = new Other(); }, inh.make()); }\n",
        "  int g = use(inh -> inh, inh.make());\n",
        "  int m() { return use(inh -> inh, inh.make()); }\n",
    ] {
        let a = format!("package p;\npublic class A extends Base {{\n{USE}{scope}}}\n");
        let calls = calls(&[("Base.java", BASE), ("A.java", a.as_str())]);
        assert!(
            targets(&calls).contains("Helper.java:.make()"),
            "{scope}: {calls:?}"
        );
    }
}

#[test]
fn a_name_scoped_to_a_subtree_still_shadows_the_field_inside_it() {
    for scope in [
        "  Object o = new Object() { Other inh = new Other(); { inh.run(); } };\n",
        "  void m() { new Object() { Other inh = new Other(); { inh.run(); } }; }\n",
        "  void m() { java.util.List.of(new Other()).forEach(inh -> inh.run()); }\n",
        "  Runnable r = () -> java.util.List.of(new Other()).forEach(inh -> inh.run());\n",
    ] {
        let a = format!("package p;\npublic class A extends Base {{\n{scope}}}\n");
        let calls = calls(&[("Base.java", BASE), ("A.java", a.as_str())]);
        assert!(
            !targets(&calls).contains("Helper.java:.run()"),
            "{scope}: {calls:?}"
        );
    }
}

#[test]
fn a_local_enum_or_interface_field_still_shadows_the_inherited_field() {
    for scope in [
        "  void m() { enum L { A; Other inh = new Other(); int g = inh.run(); } }\n",
        "  void m() { enum L { A; Other inh = new Other(); { inh.run(); } } }\n",
        "  void m() { interface I { Other inh = new Other(); int g = inh.run(); } }\n",
        "  static { interface I { Other inh = new Other(); int g = inh.run(); } }\n",
    ] {
        let a = format!("package p;\npublic class A extends Base {{\n{scope}}}\n");
        let calls = calls(&[("Base.java", BASE), ("A.java", a.as_str())]);
        assert!(
            !targets(&calls).contains("Helper.java:.run()"),
            "{scope}: {calls:?}"
        );
    }
}
