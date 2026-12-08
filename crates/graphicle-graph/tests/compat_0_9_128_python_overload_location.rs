// Adapted from Graphify 0.9.128 (124796a4), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_python_overload_impl_location.py
//! An `@overload`-ed Python callable is located at its implementation: the
//! stubs share its id, and Python keeps the undecorated `def` that follows.
//! Overloads with no implementation keep the first stub; a property setter
//! is not an overload and stays on the getter.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::fs;

fn run(source: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("m.py");
    fs::write(&path, source).unwrap();
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.join("graphify-out")),
        ..Default::default()
    };
    extract(&[path], &options).unwrap()
}

fn node(source: &str, label: &str) -> Value {
    run(source)["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label)
        .cloned()
        .unwrap_or_else(|| panic!("no {label}"))
}

#[test]
fn overloaded_function_is_located_at_its_implementation() {
    let n = node(
        "from typing import overload\n\n@overload\ndef f(x: int) -> int: ...\n@overload\n\
         def f(x: str) -> str: ...\ndef f(x):\n    return x\n",
        "f()",
    );
    assert_eq!(n["source_location"], "L7");
}

#[test]
fn overloaded_method_is_located_at_its_implementation() {
    let n = node(
        "import typing\n\nclass C:\n    @typing.overload\n    def get(self, k: int) -> int: ...\n    \
         @typing.overload\n    def get(self, k: str) -> str: ...\n    def get(self, k):\n        \
         return k\n",
        ".get()",
    );
    assert_eq!(n["source_location"], "L8");
}

#[test]
fn aliased_typing_module_overload_is_recognised() {
    let n = node(
        "import typing as t\n\n@t.overload\ndef f(x: int) -> int: ...\ndef f(x):\n    return x\n",
        "f()",
    );
    assert_eq!(n["source_location"], "L5");
}

#[test]
fn implementation_body_calls_stay_on_the_node() {
    let r = run(
        "from typing import overload\n\ndef helper():\n    return 1\n\n@overload\n\
         def f(x: int) -> int: ...\ndef f(x):\n    return helper()\n",
    );
    let id = |label: &str| {
        r["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["label"] == label)
            .and_then(|n| n["id"].as_str())
            .unwrap()
            .to_string()
    };
    let (f, helper) = (id("f()"), id("helper()"));
    assert!(r["edges"].as_array().unwrap().iter().any(|e| {
        e["relation"] == "calls" && e["source"] == f.as_str() && e["target"] == helper.as_str()
    }));
}

#[test]
fn overloads_without_implementation_keep_the_first_stub() {
    let n = node(
        "from typing import Protocol, overload\n\nclass P(Protocol):\n    @overload\n    \
         def get(self, k: int) -> int: ...\n    @overload\n    def get(self, k: str) -> str: ...\n",
        ".get()",
    );
    assert_eq!(n["source_location"], "L5");
}

#[test]
fn control_property_setter_stays_on_the_getter() {
    let n = node(
        "class C:\n    @property\n    def x(self):\n        return 1\n    @x.setter\n    \
         def x(self, v):\n        pass\n",
        ".x()",
    );
    assert_eq!(n["source_location"], "L3");
}
