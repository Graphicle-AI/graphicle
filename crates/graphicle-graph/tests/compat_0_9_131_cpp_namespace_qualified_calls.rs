// Adapted from Graphify 0.9.131 (1173376d, #6098), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_cpp_member_call_by_receiver_type.py
//! C++: `util::greet()` in another file binds the one free function whose
//! qualified name is `util::greet`; a namespace that defines no such
//! function binds nothing.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn calls(files: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths: Vec<_> = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("cache")),
            ..Default::default()
        },
    )
    .unwrap();
    let nodes: BTreeMap<&str, &Value> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    let name = |id: &str| match nodes.get(id) {
        Some(n) => {
            let file = n["source_file"].as_str().unwrap_or("").replace('\\', "/");
            format!(
                "{}:{}",
                file.rsplit('/').next().unwrap_or(""),
                n["label"].as_str().unwrap_or(id)
            )
        }
        None => format!(":{id}"),
    };
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                name(e["source"].as_str().unwrap()),
                name(e["target"].as_str().unwrap()),
            )
        })
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn cross_file_namespace_qualified_call_resolves() {
    let calls = calls(&[
        ("helper.hpp", "namespace util { void greet(); }\n"),
        (
            "helper.cpp",
            "#include \"helper.hpp\"\nnamespace util { void greet() {} }\n",
        ),
        (
            "main.cpp",
            "#include \"helper.hpp\"\nint main() { util::greet(); return 0; }\n",
        ),
    ]);
    assert!(
        calls.contains(&pair("main.cpp:main()", "helper.cpp:greet()")),
        "{calls:?}"
    );
}

#[test]
fn cross_file_namespace_qualified_call_does_not_bind_wrong_namespace() {
    let calls = calls(&[
        ("helper.cpp", "namespace util { void greet() {} }\n"),
        (
            "main.cpp",
            "int control() { util::greet(); return 0; }\nint wrong() { other::greet(); return 0; }\n",
        ),
    ]);
    assert!(
        calls.contains(&pair("main.cpp:control()", "helper.cpp:greet()")),
        "{calls:?}"
    );
    assert!(!calls.contains(&pair("main.cpp:wrong()", "helper.cpp:greet()")));
}
