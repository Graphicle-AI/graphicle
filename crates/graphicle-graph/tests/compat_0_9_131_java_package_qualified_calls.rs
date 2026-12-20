// Adapted from Graphify 0.9.131 (56cbc49e, #6099), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_member_calls.py
//! Java: `app.MathUtil.add(1, 2)` from another package binds the method of
//! exactly that package's class; a package that does not exist binds
//! nothing, and a field of an enclosing class named like the package
//! shadows it.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;

fn calls(files: &[(&str, &str)]) -> (BTreeSet<(String, String)>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths: Vec<_> = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    let cache = tempfile::tempdir().unwrap();
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(cache.path().to_path_buf()),
            ..Default::default()
        },
    )
    .unwrap();
    let calls = result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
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
    (calls, result)
}

fn find(result: &Value, label: &str, id_contains: &str) -> String {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["label"] == label && n["id"].as_str().unwrap_or("").contains(id_contains))
        .and_then(|n| n["id"].as_str())
        .unwrap_or_else(|| panic!("no {label} in {id_contains}"))
        .to_string()
}

const APP: &str =
    "package app;\npublic class MathUtil { public static int add(int a, int b) { return a + b; } }\n";

#[test]
fn package_qualified_static_method_call_resolves() {
    let (calls, result) = calls(&[
        ("app/MathUtil.java", APP),
        (
            "other/MathUtil.java",
            "package other;\npublic class MathUtil { public static int add(int a, int b) { return 0; } }\n",
        ),
        (
            "caller/Runner.java",
            "package caller;
public class Runner {
    public int go() { return app.MathUtil.add(1, 2); }
    public int wrong() { return nope.MathUtil.add(1, 2); }
}
",
        ),
    ]);
    let app_add = find(&result, ".add()", "app_mathutil");
    let other_add = find(&result, ".add()", "other_mathutil");
    let go = find(&result, ".go()", "runner");
    let wrong = find(&result, ".wrong()", "runner");
    assert!(calls.contains(&(go.clone(), app_add.clone())), "{calls:?}");
    assert!(!calls.contains(&(go, other_add.clone())));
    assert!(!calls.contains(&(wrong.clone(), app_add)));
    assert!(!calls.contains(&(wrong, other_add)));
}

#[test]
fn nested_class_enclosing_field_shadows_package_qualified_call() {
    let (calls, result) = calls(&[
        ("app/MathUtil.java", APP),
        (
            "other/MathUtil.java",
            "package other;\npublic class MathUtil { public static int add(int a, int b) { return a + b; } }\n",
        ),
        (
            "caller/Outer.java",
            "package caller;
public class Outer {
    private Object app;
    public class Inner {
        public int control() { return other.MathUtil.add(1, 2); }
        public int shadowed() { return app.MathUtil.add(1, 2); }
    }
}
",
        ),
    ]);
    let app_add = find(&result, ".add()", "app_mathutil");
    let other_add = find(&result, ".add()", "other_mathutil");
    let control = find(&result, ".control()", "inner");
    let shadowed = find(&result, ".shadowed()", "inner");
    assert!(calls.contains(&(control, other_add)), "{calls:?}");
    assert!(!calls.contains(&(shadowed, app_add)));
}
