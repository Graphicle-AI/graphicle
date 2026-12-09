// Adapted from Graphify 0.9.127, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_qualified_type_refs.py
//! A project-qualified C++ type keeps its qualifier when it binds
//! (Graphify 0.9.127, b68edf7c, #5219). `Clock::duration` binds only to a
//! definition whose qualified name ends with what was written, in the same
//! file or across files; otherwise it keeps a sourceless stub of its own. A
//! namespace alias declared in the file is expanded first, and a namespace-
//! or file-scope alias records its qualified name.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
            path
        })
        .collect::<Vec<PathBuf>>();
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.join("graphify-out")),
        parallel: false,
        ..Default::default()
    };
    extract(&paths, &options).unwrap()
}

fn nodes(result: &Value) -> &Vec<Value> {
    result["nodes"].as_array().unwrap()
}

fn sourced(node: &Value) -> bool {
    node["source_file"].as_str().is_some_and(|s| !s.is_empty())
}

fn targets(result: &Value, source_label: &str) -> BTreeSet<String> {
    let source = nodes(result)
        .iter()
        .find(|n| n["label"] == source_label && sourced(n))
        .and_then(|n| n["id"].as_str())
        .unwrap_or_else(|| panic!("no node {source_label}"))
        .to_string();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references" && e["source"] == source.as_str())
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

fn real(result: &Value, label: &str, source_file: &str) -> String {
    nodes(result)
        .iter()
        .find(|n| {
            n["label"] == label
                && n["source_file"]
                    .as_str()
                    .is_some_and(|s| s == source_file || s.ends_with(&format!("/{source_file}")))
        })
        .and_then(|n| n["id"].as_str())
        .unwrap_or_else(|| panic!("no node {label} in {source_file}"))
        .to_string()
}

#[test]
fn class_qualified_alias_does_not_bind_to_an_unrelated_field() {
    let r = run(&[
        (
            "base/clock.h",
            "struct Clock { using duration = long; };\nstruct W { Clock::duration d; };\n",
        ),
        (
            "tests/stub.cc",
            "namespace stub { struct S { int duration; }; }\n",
        ),
    ]);
    let field = real(&r, "duration", "tests/stub.cc");
    let targets = targets(&r, "W");
    assert!(
        !targets.contains(&field),
        "Clock::duration bound to an unrelated field"
    );
    let stubs = nodes(&r)
        .iter()
        .filter(|n| {
            n["id"].as_str().is_some_and(|id| targets.contains(id)) && n["label"] == "duration"
        })
        .collect::<Vec<_>>();
    assert_eq!(stubs.len(), 1, "{targets:?}");
    assert!(!sourced(stubs[0]), "{targets:?}");
}

#[test]
fn qualified_name_does_not_bind_to_a_type_under_another_namespace() {
    let r = run(&[
        ("a.cc", "namespace other { struct Conn { int fd; }; }\n"),
        ("b.cc", "struct Use { net::Conn c; };\n"),
    ]);
    assert!(!targets(&r, "Use").contains(&real(&r, "Conn", "a.cc")));
}

#[test]
fn same_file_type_with_the_same_tail_under_another_qualifier_is_not_bound() {
    let r = run(&[(
        "one.cc",
        "namespace a { struct duration { int x; }; }\n\
         struct Clock { using duration = int; };\n\
         struct W { Clock::duration d; a::duration e; };\n",
    )]);
    let targets = targets(&r, "W");
    let local = real(&r, "duration", "one.cc");
    // `a::duration` is still the local struct; `Clock::duration` is not it.
    assert!(targets.contains(&local), "{targets:?}");
    assert!(
        targets.iter().any(|t| *t != local),
        "Clock::duration collapsed onto a::duration"
    );
}

#[test]
fn qualified_name_still_binds_to_its_own_definition_across_files() {
    let r = run(&[
        (
            "net/conn.cc",
            "namespace outer { namespace net { struct Conn { int fd; }; } }\n",
        ),
        (
            "use.cc",
            "struct Use { net::Conn c; };\nstruct Full { outer::net::Conn c; };\n",
        ),
    ]);
    let conn = real(&r, "Conn", "net/conn.cc");
    assert!(targets(&r, "Use").contains(&conn));
    assert!(targets(&r, "Full").contains(&conn));
}

#[test]
fn qualified_name_still_binds_in_the_same_file() {
    let r = run(&[(
        "ns.cc",
        "namespace net { struct Conn { int fd; }; }\nstruct Use { net::Conn c; };\n",
    )]);
    assert!(targets(&r, "Use").contains(&real(&r, "Conn", "ns.cc")));
}

#[test]
fn template_arguments_of_a_qualified_type_are_still_references() {
    let r = run(&[
        ("a.cc", "struct HttpClient { int x; };\n"),
        ("b.cc", "struct Pool { lib::Box<HttpClient> clients; };\n"),
    ]);
    assert!(targets(&r, "Pool").contains(&real(&r, "HttpClient", "a.cc")));
}

/// `a_b::X` and `a::b::X` (and `A::x` / `a::X`) slug to the same id; each
/// reference must still bind to its own definition, not share one stub.
#[test]
fn qualifiers_that_slug_alike_keep_separate_stubs() {
    let r = run(&[
        ("flat.cc", "namespace a_b { struct X { int i; }; }\n"),
        (
            "nested.cc",
            "namespace a { namespace b { struct X { int j; }; } }\n",
        ),
        (
            "use.cc",
            "struct U1 { a_b::X x; };\nstruct U2 { a::b::X y; };\n",
        ),
    ]);
    let by_qualified = nodes(&r)
        .iter()
        .filter(|n| n["label"] == "X" && sourced(n))
        .map(|n| {
            (
                n["_cpp_qualified"].as_str().unwrap_or("").to_string(),
                n["id"].as_str().unwrap().to_string(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let (u1, u2) = (targets(&r, "U1"), targets(&r, "U2"));
    assert!(
        u1.contains(&by_qualified["a_b::X"]),
        "{by_qualified:?} {u1:?}"
    );
    assert!(
        u2.contains(&by_qualified["a::b::X"]),
        "{by_qualified:?} {u2:?}"
    );
    assert!(!u1.contains(&by_qualified["a::b::X"]));
    assert!(!u2.contains(&by_qualified["a_b::X"]));
}

#[test]
fn qualified_stubs_differing_only_in_case_stay_apart() {
    let r = run(&[(
        "use.cc",
        "struct U1 { Lib::item a; };\nstruct U2 { lib::Item b; };\n",
    )]);
    assert!(targets(&r, "U1").is_disjoint(&targets(&r, "U2")));
}

/// `namespace N = outer::net; N::Conn` names `outer::net::Conn`.
#[test]
fn namespace_alias_qualifier_binds_to_the_aliased_definition() {
    let r = run(&[
        (
            "net.h",
            "namespace outer { namespace net { struct Conn { int fd; }; } }\n",
        ),
        (
            "use.cc",
            "namespace N = outer::net;\nstruct Use { N::Conn c; };\n",
        ),
    ]);
    assert!(targets(&r, "Use").contains(&real(&r, "Conn", "net.h")));
}

#[test]
fn namespace_alias_to_another_namespace_stays_unbound() {
    let r = run(&[
        (
            "net.h",
            "namespace outer { namespace net { struct Conn { int fd; }; } }\n",
        ),
        (
            "use.cc",
            "namespace N = outer::db;\nstruct Use { N::Conn c; };\n",
        ),
    ]);
    assert!(!targets(&r, "Use").contains(&real(&r, "Conn", "net.h")));
}

#[test]
fn namespace_alias_of_std_is_a_std_reference() {
    let r = run(&[
        (
            "mine.h",
            "namespace chrono { struct seconds { long n; }; }\n",
        ),
        (
            "use.cc",
            "namespace chr = std::chrono;\nstruct Use { chr::seconds s; };\n",
        ),
    ]);
    assert!(!targets(&r, "Use").contains(&real(&r, "seconds", "mine.h")));
}

/// `Clock::duration` reaches `namespace Clock { using duration = long; }`.
#[test]
fn qualified_reference_binds_to_a_namespace_alias_in_another_file() {
    let r = run(&[
        ("clock.h", "namespace Clock { using duration = long; }\n"),
        ("use.cc", "struct W { Clock::duration d; };\n"),
    ]);
    assert!(targets(&r, "W").contains(&real(&r, "duration", "clock.h")));
}

#[test]
fn qualified_reference_skips_an_alias_under_another_namespace() {
    let r = run(&[
        ("clock.h", "namespace Timer { using duration = long; }\n"),
        ("use.cc", "struct W { Clock::duration d; };\n"),
    ]);
    assert!(!targets(&r, "W").contains(&real(&r, "duration", "clock.h")));
}
