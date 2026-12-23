// Adapted from Graphify 0.9.132 (7650a89f, 7acf6f44), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_csharp_explicit_interface.py
//! An interface member dispatches to the explicit implementation of its own
//! interface (`int IA.Get()`), never to that of another one.
mod compat132;
use compat132::{Corpus, edges, nodes};
use serde_json::Value;
use std::collections::BTreeSet;

/// `dispatches_to` edges as (interface member line, implementation line).
fn dispatches(source: &str) -> BTreeSet<(String, String)> {
    let corpus = Corpus::new();
    let path = corpus.write("Service.cs", source);
    let result = corpus.extract(&[path]);
    let line = |id: &Value| {
        nodes(&result)
            .iter()
            .find(|n| n["id"] == *id)
            .and_then(|n| n["source_location"].as_str())
            .unwrap()
            .to_string()
    };
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "dispatches_to")
        .map(|e| (line(&e["source"]), line(&e["target"])))
        .collect()
}

fn pairs(want: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    want.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn each_interface_reaches_its_own_explicit_implementation() {
    let source = "namespace Demo\n{\n    public interface IA { int Get(); }\n    public interface IB { int Get(); }\n    public class Service : IA, IB\n    {\n        int IA.Get() { return 1; }\n        int IB.Get() { return 2; }\n    }\n}\n";
    assert_eq!(dispatches(source), pairs(&[("L3", "L7"), ("L4", "L8")]));
}

#[test]
fn explicit_overloads_pair_with_their_interface_overloads() {
    let source = "namespace Demo\n{\n    public interface ILog\n    {\n        void Write(string message);\n        void Write(System.Exception error);\n    }\n    public class Log : ILog\n    {\n        void ILog.Write(string message) { Text(); }\n        void ILog.Write(System.Exception error) { Fault(); }\n        private void Text() { }\n        private void Fault() { }\n    }\n}\n";
    assert_eq!(dispatches(source), pairs(&[("L5", "L10"), ("L6", "L11")]));
}

#[test]
fn an_explicit_implementation_of_another_interface_is_no_target() {
    let source = "namespace Demo\n{\n    public interface IA { int Get(); }\n    public interface IB { int Get(); }\n    public class Service : IA, IB\n    {\n        int IB.Get() { return 2; }\n        public int Get() { return 1; }\n    }\n}\n";
    assert_eq!(dispatches(source), pairs(&[("L3", "L8"), ("L4", "L7")]));
}
