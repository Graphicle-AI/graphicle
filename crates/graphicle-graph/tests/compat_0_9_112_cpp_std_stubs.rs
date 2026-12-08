// Adapted from Graphify 0.9.112, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_std_stubs.py
//! A `std::`-qualified type is not a project symbol and must not bind to one
//! (Graphify 0.9.112, 5aec2d1a, #5219). The reference stays, on a sourceless
//! stub of its own that the corpus rewire skips; template arguments inside a
//! std type are the project's own types and stay references.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

const HISTORY: &str = "#include <chrono>
namespace { using seconds = std::chrono::duration<double>; }
double age() { return seconds(1).count(); }
";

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

fn by_id(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

fn label_of(nodes: &BTreeMap<String, Value>, id: &str) -> String {
    nodes
        .get(id)
        .and_then(|n| n["label"].as_str())
        .unwrap_or(id)
        .to_string()
}

fn references(result: &Value) -> impl Iterator<Item = &Value> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
}

fn refs(result: &Value) -> BTreeSet<(String, String)> {
    let nodes = by_id(result);
    references(result)
        .map(|e| {
            (
                label_of(&nodes, e["source"].as_str().unwrap()),
                label_of(&nodes, e["target"].as_str().unwrap()),
            )
        })
        .collect()
}

fn has_source(node: &Value) -> bool {
    node["source_file"].as_str().is_some_and(|s| !s.is_empty())
}

fn project_symbol(result: &Value, label: &str) -> String {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && has_source(n))
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn targets(result: &Value, source_label: &str) -> BTreeSet<String> {
    let source = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == source_label)
        .unwrap()["id"]
        .clone();
    references(result)
        .filter(|e| e["source"] == source)
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

fn has(refs: &BTreeSet<(String, String)>, source: &str, target: &str) -> bool {
    refs.contains(&(source.to_string(), target.to_string()))
}

#[test]
fn std_qualified_type_does_not_bind_to_a_project_alias_of_the_same_name() {
    let r = run(&[
        ("libc/src/history.cc", HISTORY),
        (
            "libb/src/user.cc",
            "#include <chrono>\nstruct Timer { std::chrono::seconds wait; };\n",
        ),
    ]);
    let nodes = by_id(&r);
    let alias = project_symbol(&r, "seconds");
    let targets = targets(&r, "Timer");
    assert!(
        !targets.contains(&alias),
        "Timer's std::chrono::seconds bound to the project alias"
    );
    // The reference itself is kept, on the standard library's own stub.
    let std_stubs = targets
        .iter()
        .map(|t| &nodes[t])
        .filter(|n| n["label"] == "seconds")
        .collect::<Vec<_>>();
    assert_eq!(std_stubs.len(), 1);
    assert!(!has_source(std_stubs[0]));
    assert!(
        !references(&r).any(|e| e["target"] == alias.as_str() && e["source"] != alias.as_str()),
        "the project's own `seconds` alias picked up a phantom reference"
    );
}

#[test]
fn leading_global_scope_and_nested_std_namespaces_are_covered() {
    let r = run(&[
        ("history.cc", HISTORY),
        (
            "user.cc",
            "#include <chrono>\nstruct A { ::std::chrono::seconds a; std::chrono::seconds b; };\n",
        ),
    ]);
    assert!(!targets(&r, "A").contains(&project_symbol(&r, "seconds")));
}

/// Only `std::`-qualified names are fenced off: a project type referenced
/// by its bare name keeps resolving across files.
#[test]
fn unqualified_name_still_binds_to_the_project_symbol() {
    let r = run(&[
        ("types.hpp", "struct Ticks {};\n"),
        (
            "user.cc",
            "#include \"types.hpp\"\nstruct Clock { Ticks t; };\n",
        ),
    ]);
    assert!(has(&refs(&r), "Clock", "Ticks"));
    assert!(targets(&r, "Clock").contains(&project_symbol(&r, "Ticks")));
}

#[test]
fn template_arguments_of_a_std_type_are_still_references() {
    let r = run(&[
        ("client.hpp", "struct HttpClient {};\nstruct Auth {};\n"),
        (
            "svc.cc",
            "#include <vector>\n#include <map>\n#include <string>\n#include \"client.hpp\"\n\
             struct Svc {\n  std::vector<HttpClient> clients;\n\
             \x20 std::map<std::string, Auth> auth;\n};\n",
        ),
    ]);
    let refs = refs(&r);
    assert!(has(&refs, "Svc", "HttpClient"));
    assert!(has(&refs, "Svc", "Auth"));
    // And the std containers themselves are still referenced, as before.
    assert!(has(&refs, "Svc", "vector") && has(&refs, "Svc", "map"));
}

#[test]
fn a_project_type_in_a_project_namespace_still_resolves() {
    let r = run(&[
        ("net.hpp", "namespace net { struct Socket {}; }\n"),
        (
            "app.cc",
            "#include \"net.hpp\"\nstruct App { net::Socket s; };\n",
        ),
    ]);
    assert!(has(&refs(&r), "App", "Socket"));
}

/// `struct string {}` in the file must not absorb `std::string`.
#[test]
fn a_local_type_named_like_a_std_one_does_not_capture_the_std_reference() {
    let r = run(&[(
        "a.cc",
        "#include <string>\nstruct string {};\nstruct Holder { std::string s; string t; };\n",
    )]);
    let nodes = by_id(&r);
    let local = project_symbol(&r, "string");
    let targets = targets(&r, "Holder");
    // The bare `string` is the local type.
    assert!(targets.contains(&local));
    assert!(
        targets
            .iter()
            .any(|t| nodes[t]["label"] == "string" && !has_source(&nodes[t])),
        "std::string should keep its own stub"
    );
}
