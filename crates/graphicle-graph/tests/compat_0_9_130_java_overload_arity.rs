// Adapted from Graphify 0.9.130 (9a851bfd, #5968), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_overloads.py
//! A Java call never binds an overload its arity rules out: when the
//! argument count does not pick one, the first declared of those that fit
//! stands for the name, in the same-file walk, the member resolver and the
//! inherited bare-call path.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const BUILDS: &str = "class Svc {\n  String build(String a) { return a; }\n  String build(String a, Integer n) { return a; }\n  String build(String a, Boolean b) { return a; }\n  String same() { return build(\"x\", true); }\n}\n";
const BUILD_CALLER: &str = "class Caller {\n  private final Svc svc = new Svc();\n  String direct() { return svc.build(\"x\", Boolean.TRUE); }\n}\n";

fn run(files: &[(&str, &str)]) -> Value {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| {
            let p = root.join(name);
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

fn assert_two_argument_build(r: &Value, caller_label: &str) {
    let nodes = r["nodes"].as_array().unwrap();
    let builds: BTreeMap<String, String> = nodes
        .iter()
        .filter(|n| {
            n["label"] == ".build()" && n["source_file"].as_str().is_some_and(|f| !f.is_empty())
        })
        .map(|n| {
            (
                n["source_location"].as_str().unwrap().to_string(),
                n["id"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let caller = nodes
        .iter()
        .find(|n| n["label"] == caller_label)
        .and_then(|n| n["id"].as_str())
        .unwrap()
        .to_string();
    let calls: BTreeSet<(String, String)> = r["edges"]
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
        .collect();
    assert!(
        !calls.contains(&(caller.clone(), builds["L2"].clone())),
        "{caller_label}: {calls:?}"
    );
    // Which of the two 2-argument overloads runs depends on argument types:
    // the first declared one stands for the name.
    assert!(
        calls.contains(&(caller, builds["L3"].clone())),
        "{caller_label}: {calls:?}"
    );
}

#[test]
fn same_file_call_never_binds_an_overload_its_arity_rules_out() {
    assert_two_argument_build(&run(&[("Svc.java", BUILDS)]), ".same()");
}

#[test]
fn member_call_never_binds_an_overload_its_arity_rules_out() {
    assert_two_argument_build(
        &run(&[("Svc.java", BUILDS), ("Caller.java", BUILD_CALLER)]),
        ".direct()",
    );
}

#[test]
fn inherited_bare_call_never_binds_an_overload_its_arity_rules_out() {
    let sub = "class Sub extends Svc {\n  String go() { return build(\"x\", 1); }\n}\n";
    assert_two_argument_build(&run(&[("Svc.java", BUILDS), ("Sub.java", sub)]), ".go()");
}
