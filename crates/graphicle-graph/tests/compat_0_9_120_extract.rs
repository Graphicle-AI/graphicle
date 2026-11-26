// Adapted from Graphify 0.9.120 (640a7abd), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_python_import_scope_leak_5421.py
//! A function-local Python import binds its name in that function alone: a
//! sibling function's bare call of the same name keeps resolving to the
//! file's own definition (#5421).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

fn run(mod_source: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let write = |rel: &str, text: &str| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    let files = [
        write("pkg/helper.py", "def target():\n    return 1\n"),
        write("pkg/mod.py", mod_source),
    ];
    extract(
        &files,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join("graphify-out")),
            ..Default::default()
        },
    )
    .unwrap()
}

fn ids(result: &Value, label: &str, file: &str) -> BTreeSet<String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["label"].as_str().map(|l| l.trim_start_matches('.')) == Some(label)
                && n["source_file"]
                    .as_str()
                    .is_some_and(|f| Path::new(f).ends_with(file))
        })
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect()
}

fn call_targets(result: &Value, caller: &str, file: &str) -> BTreeSet<String> {
    let callers = ids(result, caller, file);
    assert!(!callers.is_empty(), "{caller}");
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls" && callers.contains(e["source"].as_str().unwrap()))
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn sibling_call_is_not_bound_by_another_functions_local_import() {
    let result = run(
        "def target():\n    return 0\n\ndef caller():\n    from .helper import target\n    target()\n\ndef other_caller():\n    target()\n",
    );
    let other = call_targets(&result, "other_caller()", "pkg/mod.py");
    assert!(
        !other.is_disjoint(&ids(&result, "target()", "pkg/mod.py")),
        "{other:?}"
    );
    assert!(
        other.is_disjoint(&ids(&result, "target()", "pkg/helper.py")),
        "{other:?}"
    );
}

#[test]
fn own_local_import_still_resolves() {
    let result = run(
        "def target():\n    return 0\n\ndef caller():\n    from .helper import target\n    target()\n",
    );
    let own = call_targets(&result, "caller()", "pkg/mod.py");
    assert!(
        !own.is_disjoint(&ids(&result, "target()", "pkg/helper.py")),
        "{own:?}"
    );
}
