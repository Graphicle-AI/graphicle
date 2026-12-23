// Adapted from Graphify 0.9.132 (e68e7286), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_swift_underscore_ids.py
//! `bar()` / `_bar()` and `run()` / `Run()` are separate methods of one Swift
//! type: a call through a typed receiver reaches the one it names.
mod compat132;
use compat132::{Corpus, edges, nodes};
use serde_json::Value;
use std::collections::BTreeSet;

const FOO: &str = "class Foo {\n    func bar() { helper() }\n    func _bar() { other() }\n    func helper() {}\n    func other() {}\n    func Run() {}\n    func caller() { _bar(); bar(); run(); Run() }\n}\n\nextension Foo {\n    func run() { helper() }\n}\n\nclass User {\n    let foo: Foo = Foo()\n    func use() { foo._bar(); foo.bar() }\n}\n";
const CLIENT: &str = "class Client {\n    let foo: Foo = Foo()\n    func useBar() { foo.bar() }\n    func useUnderscoreBar() { foo._bar() }\n}\n";

fn run(files: &[(&str, &str)]) -> Value {
    let corpus = Corpus::new();
    let paths: Vec<_> = files
        .iter()
        .map(|(name, text)| corpus.write(name, text))
        .collect();
    corpus.extract(&paths)
}

/// Calls as (caller label, callee label), each label naming one node.
fn calls(result: &Value) -> BTreeSet<(String, String)> {
    let label = |id: &Value| {
        let found: Vec<_> = nodes(result).iter().filter(|n| n["id"] == *id).collect();
        assert_eq!(found.len(), 1, "{id}");
        found[0]["label"].as_str().unwrap().to_string()
    };
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| (label(&e["source"]), label(&e["target"])))
        .collect()
}

fn has(calls: &BTreeSet<(String, String)>, from: &str, to: &str) -> bool {
    calls.contains(&(from.to_string(), to.to_string()))
}

#[test]
fn typed_receiver_calls_reach_each_twin() {
    let found = calls(&run(&[("Sources/Foo.swift", FOO)]));
    assert!(has(&found, ".use()", ".bar()"), "{found:?}");
    assert!(has(&found, ".use()", "._bar()"), "{found:?}");
    assert!(has(&found, ".bar()", ".helper()") && has(&found, "._bar()", ".other()"));
    assert!(has(&found, ".caller()", ".run()") && has(&found, ".caller()", ".Run()"));
}

#[test]
fn a_cross_file_typed_receiver_binds_the_exact_twin() {
    let found = calls(&run(&[
        ("Sources/Foo.swift", FOO),
        ("Sources/Client.swift", CLIENT),
    ]));
    assert!(has(&found, ".useBar()", ".bar()"), "{found:?}");
    assert!(!has(&found, ".useBar()", "._bar()"), "{found:?}");
    assert!(has(&found, ".useUnderscoreBar()", "._bar()"), "{found:?}");
    assert!(!has(&found, ".useUnderscoreBar()", ".bar()"), "{found:?}");
}
