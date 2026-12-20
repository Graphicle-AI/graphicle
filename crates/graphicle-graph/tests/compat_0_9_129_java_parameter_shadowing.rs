// Adapted from Graphify 0.9.129 (46395b42, #5925), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_parameter_shadowing.py
//! A Java parameter hides a field of its name whatever the parameter's type:
//! a parameter whose type is not a project type (`String`, `int`, a type
//! variable, an array) no longer lets the field's type stand in.
use graphicle::api::{ExtractOptions, extract};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const NAME: &str = "class Name {
  Name(String s) { }
  String trim() { return null; }
}
";

fn targets(members: &str, caller: &str) -> BTreeSet<String> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    let order = format!("class Order {{\n  private Name name;\n{members}\n}}\n");
    for (name, body) in [("Name.java", NAME), ("Order.java", order.as_str())] {
        let p = root.join(name);
        fs::write(&p, body).unwrap();
        paths.push(p);
    }
    let r = extract(
        &paths,
        &ExtractOptions {
            cache_root: Some(root.join("graphicle-out")),
            ..Default::default()
        },
    )
    .unwrap();
    let label: BTreeMap<&str, &str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["label"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert!(label.values().any(|l| *l == caller), "{caller}: {label:?}");
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && label[e["source"].as_str().unwrap()] == caller)
        .map(|e| label[e["target"].as_str().unwrap()].to_string())
        .collect()
}

#[test]
fn a_parameter_hides_the_field() {
    for params in [
        "String name",
        "final String name",
        "java.lang.String name",
        "int name",
        "String[] name",
        "String... name",
        "Name... name",
        "int other, String name",
    ] {
        let got = targets(&format!("  void go({params}) {{ name.trim(); }}"), ".go()");
        assert!(!got.contains(".trim()"), "{params}: {got:?}");
    }
}

#[test]
fn a_type_variable_parameter_hides_the_field() {
    let got = targets("  <T> void go(T name) { name.trim(); }", ".go()");
    assert!(!got.contains(".trim()"), "{got:?}");
}

#[test]
fn a_constructor_parameter_hides_the_field() {
    let got = targets(
        "  Order(String name) { this.name = new Name(name.trim()); }",
        ".Order()",
    );
    assert!(!got.contains(".trim()"), "{got:?}");
}

#[test]
fn the_field_is_still_the_receiver_where_nothing_hides_it() {
    for members in [
        "  void go() { name.trim(); }",
        "  void go(String other) { name.trim(); }",
        "  void go(Name name) { name.trim(); }",
        // `this.` names the field even where a parameter hides it.
        "  void go(String name) { this.name.trim(); }",
        // Another method's parameter hides nothing here.
        "  void set(String name) { }\n  void go() { name.trim(); }",
    ] {
        let got = targets(members, ".go()");
        assert!(got.contains(".trim()"), "{members}: {got:?}");
    }
}
