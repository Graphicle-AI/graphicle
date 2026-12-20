// Adapted from Graphify 0.9.129 (0352434d, #5924), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_method_references.py
//! A Java method reference (`svc::run`) is an INFERRED `indirect_call` to
//! the method it names. The receiver is typed as for `svc.run()`; one that
//! cannot be typed, `Type::new`, and an overloaded name bind nothing.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const SVC: &str = "package demo;
public class Svc extends Base {
    public static final Svc INSTANCE = new Svc();
    public static Svc create() { return INSTANCE; }
    public void tick() { }
    public static void stat() { }
    public void over(String a) { }
    public void over(String a, int n) { }
}
";
const BASE: &str = "package demo;
public class Base {
    protected Svc inheritedSvc;
    public void up() { }
}
";

/// `(caller, relation, Owner.method, edge, target's source file)` for every
/// call-like edge.
type Link = (String, String, String, Value, String);

fn links(root: &Path, files: &[(&str, &str)]) -> Vec<Link> {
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
            cache_root: Some(root.join("graphicle-out")),
            ..Default::default()
        },
    )
    .unwrap();
    let nodes = r["nodes"].as_array().unwrap();
    let label: BTreeMap<&str, String> = nodes
        .iter()
        .map(|n| {
            let l = n["label"].as_str().unwrap_or("");
            (
                n["id"].as_str().unwrap_or(""),
                l.trim_matches(|c| c == '.' || c == '(' || c == ')')
                    .to_string(),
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
    let owner: BTreeMap<&str, String> = edges
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap_or(""),
                label[e["source"].as_str().unwrap_or("")].clone(),
            )
        })
        .collect();
    edges
        .iter()
        .filter(|e| matches!(e["relation"].as_str(), Some("calls" | "indirect_call")))
        .map(|e| {
            let t = e["target"].as_str().unwrap_or("");
            (
                label[e["source"].as_str().unwrap_or("")].clone(),
                e["relation"].as_str().unwrap().to_string(),
                format!(
                    "{}.{}",
                    owner.get(t).map_or("None", String::as_str),
                    label[t]
                ),
                e.clone(),
                file.get(t).copied().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn refs(members: &str) -> BTreeSet<String> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let caller = format!("package demo;\npublic class Caller extends Base {{\n{members}\n}}\n");
    links(
        &root,
        &[
            ("Svc.java", SVC),
            ("Base.java", BASE),
            ("Caller.java", &caller),
        ],
    )
    .into_iter()
    .filter(|(c, relation, ..)| c == "go" && relation == "indirect_call")
    .map(|(_, _, target, ..)| target)
    .collect()
}

#[test]
fn a_method_reference_reaches_the_method() {
    for (members, target) in [
        (
            "void run() { } void go() { exec(this::run); }",
            "Caller.run",
        ),
        ("void go() { exec(super::up); }", "Base.up"),
        (
            "private Svc svc; void go() { exec(svc::tick); }",
            "Svc.tick",
        ),
        (
            "private Svc svc; void go() { exec(this.svc::tick); }",
            "Svc.tick",
        ),
        ("void go() { exec(inheritedSvc::tick); }", "Svc.tick"),
        ("void go(Svc s) { exec(s::tick); }", "Svc.tick"),
        (
            "void go() { Svc s = new Svc(); Runnable r = s::tick; }",
            "Svc.tick",
        ),
        ("Runnable go(Svc s) { return s::tick; }", "Svc.tick"),
        ("void go() { exec(Svc::stat); }", "Svc.stat"),
        ("void go() { exec(Svc::tick); }", "Svc.tick"),
        ("void go() { exec(demo.Svc::stat); }", "Svc.stat"),
        (
            "static class In { static void deep() { } } void go() { exec(Caller.In::deep); }",
            "In.deep",
        ),
        ("void go() { exec(Svc::<String>stat); }", "Svc.stat"),
        ("void go() { exec(new Svc()::tick); }", "Svc.tick"),
        ("void go() { exec(Svc.create()::tick); }", "Svc.tick"),
        ("void go() { exec(Svc.INSTANCE::tick); }", "Svc.tick"),
        ("void go(Svc s) { exec(s::up); }", "Base.up"),
        ("void go(Svc s) { run(() -> exec(s::tick)); }", "Svc.tick"),
    ] {
        let got = refs(members);
        assert!(got.contains(target), "{members}: {got:?}");
    }
}

#[test]
fn a_generic_type_receiver_names_its_type() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let got = links(
        &root,
        &[
            ("Box.java", "class Box<T> { void open() { } }\n"),
            (
                "Use.java",
                "class Use { void go() { exec(Box<String>::open); } }\n",
            ),
        ],
    );
    assert!(
        got.iter()
            .any(|(c, r, t, ..)| c == "go" && r == "indirect_call" && t == "Box.open"),
        "{got:?}"
    );
}

#[test]
fn a_qualified_type_names_the_class_of_that_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let got = links(
        &root,
        &[
            (
                "a/Svc.java",
                "package com.a;\npublic class Svc { public static void stat() { } }\n",
            ),
            (
                "b/Svc.java",
                "package com.b;\npublic class Svc { public static void stat() { } }\n",
            ),
            (
                "Use.java",
                "package use;\nclass Use { void go() { exec(com.b.Svc::stat); } }\n",
            ),
        ],
    );
    assert_eq!(got.len(), 1, "{got:?}");
    let (_, relation, target, _, file) = &got[0];
    assert_eq!(
        (relation.as_str(), target.as_str()),
        ("indirect_call", "Svc.stat")
    );
    // Upstream checks the target id (`..b_svc_svc_stat`); the method of
    // com.b's class is the one in b/Svc.java.
    assert!(file.replace('\\', "/").ends_with("b/Svc.java"), "{file}");
}

#[test]
fn a_qualified_generic_type_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let got = links(
        &root,
        &[
            (
                "Box.java",
                "package demo;\npublic class Box<T> { public void open() { } }\n",
            ),
            (
                "Use.java",
                "package use;\nclass Use { void go() { exec(demo.Box<String>::open); } }\n",
            ),
        ],
    );
    assert!(
        got.iter()
            .any(|(c, r, t, ..)| c == "go" && r == "indirect_call" && t == "Box.open"),
        "{got:?}"
    );
}

#[test]
fn an_undecided_method_reference_binds_nothing() {
    for members in [
        // Overloads: no argument list says which one.
        "void go(Svc s) { exec(s::over); }",
        // A constructor is not a method of that name.
        "void go() { exec(Svc::new); exec(int[]::new); }",
        // The receiver's type is unknown, or declares no such method.
        "void go() { var s = unknown(); exec(s::tick); }",
        "void go(Svc s) { exec(s::missing); }",
        "void go(String s) { exec(s::tick); }",
        // A local named like the field hides it.
        "private Svc svc; void go() { String svc = null; exec(svc::tick); }",
        // A local, parameter or field named like the package hides it.
        "void go() { Other demo = null; exec(demo.Svc::stat); }",
        "void go(Other demo) { exec(demo.Svc::stat); }",
        "private Other demo; void go() { exec(demo.Svc::stat); }",
        // A package that declares no such class.
        "void go() { exec(other.Svc::stat); }",
    ] {
        let got = refs(members);
        assert!(got.is_empty(), "{members}: {got:?}");
    }
}

#[test]
fn the_edge_is_inferred_and_marked_as_a_method_reference() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let got = links(
        &root,
        &[(
            "A.java",
            "class A {\n  void run() { }\n  void go() {\n    exec(this::run);\n  }\n}\n",
        )],
    );
    assert_eq!(got.len(), 1, "{got:?}");
    let (_, relation, target, edge, _) = &got[0];
    assert_eq!(
        (relation.as_str(), target.as_str()),
        ("indirect_call", "A.run")
    );
    assert_eq!(edge["confidence"], "INFERRED");
    assert_eq!(edge["confidence_score"], 0.85);
    assert_eq!(edge["context"], "method_reference");
    assert_eq!(edge["source_location"], "L4");
}

#[test]
fn a_direct_call_to_the_same_method_wins() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let got = links(
        &root,
        &[
            ("Svc.java", SVC),
            ("Base.java", BASE),
            (
                "Use.java",
                "package demo;\nclass Use { void go(Svc s) { exec(s::tick); s.tick(); } }\n",
            ),
        ],
    );
    let relations: Vec<&str> = got
        .iter()
        .filter(|(_, _, t, ..)| t == "Svc.tick")
        .map(|(_, r, ..)| r.as_str())
        .collect();
    assert_eq!(relations, vec!["calls"], "{got:?}");
}
