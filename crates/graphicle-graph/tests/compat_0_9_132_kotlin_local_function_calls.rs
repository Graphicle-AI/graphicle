// Adapted from Graphify 0.9.132 (de63f66b, #6186), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_local_function_calls.py
//! The calls a Kotlin local function makes belong to its enclosing
//! function; a member function keeps its own calls.
mod compat132;
use compat132::*;

const SOURCE: &str = "package test\n\nfun helper(x: Int): Int = x\n\nclass Pool {\n    fun outer(): Int {\n        fun localPass(): Int = helper(1)\n        return localPass()\n    }\n\n    fun member(): Int = helper(2)\n}\n";

fn locations(result: &serde_json::Value, from: &str, to: &str) -> Vec<String> {
    let (from, to) = (id_of(result, from), id_of(result, to));
    edges(result)
        .iter()
        .filter(|e| e["source"] == from && e["target"] == to && e["relation"] == "calls")
        .map(|e| e["source_location"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn local_function_call_is_attributed_to_the_enclosing_function() {
    let c = Corpus::new();
    let result = c.run(&[("Pool.kt", SOURCE)]);
    let labels = all_labels(&result);
    assert!(
        !labels.iter().any(|l| l.contains("localPass")),
        "{labels:?}"
    );
    let hits = locations(&result, ".outer()", "helper()");
    assert!(hits.iter().any(|l| l == "L7"), "{hits:?}");
}

#[test]
fn member_function_keeps_its_own_calls() {
    let c = Corpus::new();
    let result = c.run(&[("Pool.kt", SOURCE)]);
    let hits = locations(&result, ".member()", "helper()");
    assert!(hits.iter().any(|l| l == "L11"), "{hits:?}");
}
