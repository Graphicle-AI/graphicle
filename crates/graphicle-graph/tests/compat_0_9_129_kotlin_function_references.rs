// Adapted from Graphify 0.9.129 (86e46cd5, #5926), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_function_references.py
//! A Kotlin function reference (`xs.filter(::isOk)`) is an INFERRED
//! `indirect_call`: a method of the caller's class or one it inherits, else
//! a function in scope; another class's method is never what it names.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

/// `(caller, relation, Owner + target label, edge, target's source file)`.
type Link = (String, String, String, Value, String);

fn links(files: &[(&str, &str)]) -> Vec<Link> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut paths = vec![];
    for (name, body) in files {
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
    let nodes = r["nodes"].as_array().unwrap();
    let label: BTreeMap<&str, &str> = nodes
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["label"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let file: BTreeMap<&str, &str> = nodes
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or(""),
                n["source_file"].as_str().unwrap_or(""),
            )
        })
        .collect();
    let edges = r["edges"].as_array().unwrap();
    let owner: BTreeMap<&str, &str> = edges
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap(),
                label[e["source"].as_str().unwrap()],
            )
        })
        .collect();
    edges
        .iter()
        .filter(|e| matches!(e["relation"].as_str(), Some("calls" | "indirect_call")))
        .map(|e| {
            let t = e["target"].as_str().unwrap();
            (
                label[e["source"].as_str().unwrap()].to_string(),
                e["relation"].as_str().unwrap().to_string(),
                format!("{}{}", owner.get(t).copied().unwrap_or(""), label[t]),
                e.clone(),
                file.get(t).copied().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn triples(links: &[Link]) -> Vec<(&str, &str, &str)> {
    links
        .iter()
        .map(|(c, r, t, ..)| (c.as_str(), r.as_str(), t.as_str()))
        .collect()
}

const IS_OK: &str = "fun isOk(x: Int): Boolean = x > 0\n";

#[test]
fn a_reference_to_a_function_in_the_file() {
    for body in [
        "fun go(xs: List<Int>): List<Int> { return xs.filter(::isOk) }",
        "fun go(xs: List<Int>) = xs.filter(::isOk)",
        "fun go() { val f = ::isOk }",
        "fun go() { val f = listOf(::isOk) }",
        "fun go(xs: List<Int>) { run { xs.filter(::isOk) } }",
    ] {
        let source = format!("{IS_OK}{body}\n");
        let got = links(&[("A.kt", &source)]);
        assert_eq!(
            triples(&got),
            vec![("go()", "indirect_call", "isOk()")],
            "{body}"
        );
        let edge = &got[0].3;
        assert_eq!(edge["confidence"], "INFERRED");
        assert_eq!(edge["confidence_score"], 0.85);
        assert_eq!(edge["context"], "function_reference");
    }
}

#[test]
fn a_reference_to_an_imported_function() {
    let a = format!("package a\n{IS_OK}");
    let got = links(&[
        ("A.kt", &a),
        (
            "B.kt",
            "package b\nimport a.isOk\nfun go(xs: List<Int>): List<Int> {\n  return xs.filter(::isOk)\n}\n",
        ),
    ]);
    assert_eq!(triples(&got), vec![("go()", "indirect_call", "isOk()")]);
}

#[test]
fn the_callers_own_method_wins() {
    let got = links(&[(
        "A.kt",
        "fun run() {}\nclass Other { fun run() {} }\nclass C {\n  fun run() {}\n  fun go() { exec(::run) }\n}\nfun top() { exec(::run) }\n",
    )]);
    let set: BTreeSet<(&str, &str, &str)> = triples(&got).into_iter().collect();
    assert_eq!(
        set,
        BTreeSet::from([
            (".go()", "indirect_call", "C.run()"),
            ("top()", "indirect_call", "run()"),
        ])
    );
}

#[test]
fn another_classs_method_does_not_hide_an_imported_function() {
    let a = format!("package a\n{IS_OK}");
    let got = links(&[
        ("A.kt", &a),
        (
            "B.kt",
            "package b\nimport a.isOk\nclass D { fun isOk(x: Int) = false }\nfun go(xs: List<Int>): List<Int> {\n  return xs.filter(::isOk)\n}\n",
        ),
    ]);
    assert_eq!(triples(&got), vec![("go()", "indirect_call", "isOk()")]);
}

const OPEN_BASE: &str = "open class Base {\n  fun ping() {}\n}\n";
const CHILD: &str = "class C : Base() {\n  fun go() { exec(::ping) }\n}\n";

#[test]
fn a_reference_to_an_inherited_method() {
    let a_then_b = format!("{OPEN_BASE}{CHILD}");
    let b_then_a = format!("{CHILD}{OPEN_BASE}");
    let a_pkg = format!("package a\n{OPEN_BASE}");
    let b_pkg = format!("package b\nimport a.Base\n{CHILD}");
    let root = format!(
        "open class Root {{\n  fun ping() {{}}\n}}\nopen class Base : Root() {{\n  fun x() {{}}\n}}\n{CHILD}"
    );
    let iface = format!(
        "interface Base {{\n  fun ping() {{}}\n}}\n{}",
        CHILD.replace("Base()", "Base")
    );
    let member_first =
        format!("fun ping() {{}}\nclass D {{ fun ping() {{}} }}\n{OPEN_BASE}{CHILD}");
    let cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (vec![("A.kt", &a_then_b)], "Base"),
        // The base is declared below, in another file, or further up.
        (vec![("A.kt", &b_then_a)], "Base"),
        (vec![("A.kt", &a_pkg), ("B.kt", &b_pkg)], "Base"),
        (vec![("A.kt", &root)], "Root"),
        // An interface's default method.
        (vec![("A.kt", &iface)], "Base"),
        // A member comes before a top-level function, and another class's
        // is not in scope.
        (vec![("A.kt", &member_first)], "Base"),
    ];
    for (files, owner) in cases {
        let got: Vec<Link> = links(&files)
            .into_iter()
            .filter(|l| l.1 == "indirect_call")
            .collect();
        let want = format!("{owner}.ping()");
        assert_eq!(
            triples(&got),
            vec![(".go()", "indirect_call", want.as_str())],
            "{files:?}"
        );
        assert_eq!(got[0].3["context"], "function_reference");
    }
}

#[test]
fn a_class_with_a_base_still_reaches_a_top_level_function() {
    let a =
        format!("{IS_OK}open class Base\nclass C : Base() {{\n  fun go() {{ exec(::isOk) }}\n}}\n");
    let got: Vec<Link> = links(&[("A.kt", &a), ("B.kt", IS_OK)])
        .into_iter()
        .filter(|l| l.1 == "indirect_call")
        .collect();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!((got[0].0.as_str(), got[0].2.as_str()), (".go()", "isOk()"));
    // Upstream checks the target id (`..a_isok`): the function in A.kt.
    assert!(got[0].4.ends_with("A.kt"), "{}", got[0].4);
}

#[test]
fn what_is_not_a_function_in_scope_gets_no_edge() {
    for source in [
        // Another class's method is not in scope under its bare name.
        "class D { fun ping() {} }\nfun go() { exec(::ping) }\n",
        // A constructor, a class literal and an unknown name are not
        // functions here.
        "class D\nfun go() { exec(::D); exec(D::class); exec(::missing) }\n",
        // Its own name is not a call to another function.
        "fun go() { exec(::go) }\n",
    ] {
        let got: Vec<Link> = links(&[("A.kt", source)])
            .into_iter()
            .filter(|l| l.1 == "indirect_call")
            .collect();
        assert!(got.is_empty(), "{source}: {got:?}");
    }
}

#[test]
fn a_direct_call_comes_first() {
    let a = format!("{IS_OK}fun go() {{\n  isOk(1)\n  exec(::isOk)\n}}\n");
    let got = links(&[("A.kt", &a)]);
    assert_eq!(triples(&got), vec![("go()", "calls", "isOk()")]);
}
