// Adapted from Graphify 0.9.129 (a6e93711, #5955), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_overload_impl_location.py
//! An `@overload`-ed nested function is located at its implementation, as
//! a top-level one is (Graphify 0.9.128): nested functions are minted by a
//! separate scan, which now runs the same stub check.
use graphicle::api::{ExtractOptions, extract};
use std::fs;

#[test]
fn overloaded_nested_function_is_located_at_its_implementation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("m.py");
    fs::write(
        &path,
        "from typing import overload\n\ndef outer():\n    @overload\n    def inner(x: int) -> int: ...\n    @overload\n    def inner(x: str) -> str: ...\n    def inner(x):\n        return x\n    return inner\n",
    )
    .unwrap();
    let r = extract(
        &[path],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
            ..Default::default()
        },
    )
    .unwrap();
    let node = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == "inner()")
        .cloned()
        .expect("inner()");
    assert_eq!(node["source_location"], "L8");
}
