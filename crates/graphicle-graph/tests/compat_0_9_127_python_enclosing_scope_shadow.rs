// Adapted from Graphify 0.9.127 (73984be4, #5798, #5658), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_python_enclosing_scope_shadow.py
//! A name a nested Python function captures from an enclosing function is a
//! variable, not a reference to a same-named function elsewhere. Class
//! scopes are skipped; a nearer import, `def` or `global` declaration wins;
//! a comprehension target stays inside its comprehension.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

type Pairs = BTreeSet<(String, String)>;

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

/// Write `files` under a fresh folder and extract them in that order.
fn run(files: &[(&str, &str)]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = files
        .iter()
        .map(|(name, body)| write(&root.join(name), body))
        .collect::<Vec<_>>();
    let options = ExtractOptions {
        cache_root: Some(root.clone()),
        ..Default::default()
    };
    extract(&paths, &options).unwrap()
}

fn edges(result: &Value, relation: &str) -> Pairs {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == relation)
        .map(|e| {
            (
                e["source"].as_str().unwrap_or("").to_string(),
                e["target"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn indirect(result: &Value) -> Pairs {
    edges(result, "indirect_call")
}

fn nid(result: &Value, label: &str, file_name: &str) -> String {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["label"] == label
                && Path::new(n["source_file"].as_str().unwrap_or(""))
                    .file_name()
                    .is_some_and(|f| f == file_name)
        })
        .and_then(|n| n["id"].as_str())
        .unwrap_or_else(|| panic!("no {label} in {file_name}"))
        .to_string()
}

fn pair(a: String, b: String) -> (String, String) {
    (a, b)
}

/// The issue's reproduction.
#[test]
fn captured_variable_does_not_bind_to_a_nested_function_elsewhere() {
    let r = run(&[
        (
            "pkg/cli.py",
            "def placeholder(graph):\n    def source(record):\n        \
             return record.get('source_file', '')\n    return [n for n in graph if source(n)]\n",
        ),
        (
            "pkg/walker.py",
            "def read_text(node, source):\n    return source[node.start:node.end]\n\n\n\
             def extract_file(path):\n    source = path.read_bytes()\n\n    def walk(node):\n        \
             return read_text(node, source)\n\n    return walk\n",
        ),
    ]);
    let walk = nid(&r, "walk()", "walker.py");
    let nested_source = nid(&r, "source()", "cli.py");
    let indirect = indirect(&r);
    assert!(
        !indirect.contains(&pair(walk.clone(), nested_source)),
        "{indirect:?}"
    );
    // The real edges stay: walk calls read_text, extract_file returns walk.
    let calls = edges(&r, "calls");
    assert!(calls.contains(&pair(walk.clone(), nid(&r, "read_text()", "walker.py"))));
    assert!(indirect.contains(&pair(nid(&r, "extract_file()", "walker.py"), walk)));
}

#[test]
fn enclosing_parameter_and_local_shadow_module_functions_elsewhere() {
    let r = run(&[
        (
            "pkg/other.py",
            "def source(x):\n    return x\n\ndef handler(x):\n    return x\n",
        ),
        (
            "pkg/main.py",
            "def run(fn):\n    return fn\n\ndef outer(path, source):\n    handler = path.open\n\n    \
             def inner(node):\n        run(handler)\n        return [source]\n\n    return inner\n",
        ),
    ]);
    let inner = nid(&r, "inner()", "main.py");
    let indirect = indirect(&r);
    // `handler` is outer's local (an argument), `source` its parameter (a
    // list element).
    assert!(!indirect.contains(&pair(inner.clone(), nid(&r, "handler()", "other.py"))));
    assert!(!indirect.contains(&pair(inner, nid(&r, "source()", "other.py"))));
}

/// A callback the enclosing function does not bind is still a reference.
#[test]
fn free_name_in_a_nested_function_still_resolves() {
    let r = run(&[
        ("pkg/other.py", "def handler(x):\n    return x\n"),
        (
            "pkg/main.py",
            "from pkg.other import handler\n\ndef run(fn):\n    return fn\n\n\
             def outer(path):\n    data = path.read_bytes()\n\n    def inner():\n        \
             return run(handler), data\n\n    return inner\n",
        ),
    ]);
    let inner = nid(&r, "inner()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, nid(&r, "handler()", "other.py"))));
}

/// A def in the enclosing scope is not a variable binding, so passing it
/// from a nested function still links to it.
#[test]
fn sibling_nested_def_passed_by_name_still_resolves() {
    let r = run(&[(
        "pkg/main.py",
        "def run(fn):\n    return fn\n\ndef outer():\n    def helper():\n        return 1\n\n    \
         def inner():\n        return run(helper)\n\n    return inner\n",
    )]);
    let inner = nid(&r, "inner()", "main.py");
    let helper = nid(&r, "helper()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, helper)));
}

/// Python skips class scope when resolving names in a method, so a class
/// attribute does not hide the module function of the same name.
#[test]
fn class_body_names_do_not_shadow_in_methods() {
    let r = run(&[(
        "pkg/main.py",
        "def run(fn):\n    return fn\n\ndef handler(x):\n    return x\n\nclass C:\n    \
         handler = 1\n\n    def m(self):\n        return run(handler)\n",
    )]);
    let m = nid(&r, ".m()", "main.py");
    assert!(indirect(&r).contains(&pair(m, nid(&r, "handler()", "main.py"))));
}

/// The nested function's own import rebinds the name, so the callback it
/// passes is the imported function, not the enclosing parameter.
#[test]
fn nearer_import_wins_over_an_enclosing_parameter() {
    let r = run(&[
        ("pkg/other.py", "def handler(x):\n    return x\n"),
        (
            "pkg/main.py",
            "def run(fn):\n    return fn\n\ndef outer(handler):\n    def inner():\n        \
             from pkg.other import handler\n        return run(handler)\n\n    return inner\n",
        ),
    ]);
    let inner = nid(&r, "inner()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, nid(&r, "handler()", "other.py"))));
}

/// `helper` is a variable in `outer` but a def in `middle`; from `inner`
/// the nearer def is what the name means.
#[test]
fn nearer_def_wins_over_a_farther_variable() {
    let r = run(&[(
        "pkg/main.py",
        "def run(fn):\n    return fn\n\ndef outer():\n    helper = 1\n\n    def middle():\n        \
         def helper():\n            return 2\n\n        def inner():\n            \
         return run(helper)\n\n        return inner\n\n    return middle, helper\n",
    )]);
    let inner = nid(&r, "inner()", "main.py");
    let helper = nid(&r, "helper()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, helper)));
}

/// `global handler` in `inner` names the module binding (lib's handler), so
/// `outer`'s local of the same name must not hide it.
#[test]
fn global_declaration_in_the_nested_function_reaches_the_module() {
    let r = run(&[
        (
            "pkg/main.py",
            "from lib import handler\n\ndef run(fn):\n    return fn()\n\ndef outer():\n    \
             handler = 1\n\n    def inner():\n        global handler\n        \
             return run(handler)\n\n    return inner, handler\n",
        ),
        ("pkg/lib.py", "def handler():\n    return 1\n"),
    ]);
    let inner = nid(&r, "inner()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, nid(&r, "handler()", "lib.py"))));
}

/// `middle` declares `handler` global, so from `inner` the free name skips
/// `outer`'s local and means the module binding.
#[test]
fn global_declaration_in_a_middle_function_hides_an_outer_local() {
    let r = run(&[
        (
            "pkg/main.py",
            "from lib import handler\n\ndef run(fn):\n    return fn()\n\ndef outer():\n    \
             handler = 1\n\n    def middle():\n        global handler\n\n        \
             def inner():\n            return run(handler)\n\n        return inner\n\n    \
             return middle, handler\n",
        ),
        ("pkg/lib.py", "def handler():\n    return 1\n"),
    ]);
    let inner = nid(&r, "inner()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, nid(&r, "handler()", "lib.py"))));
}

/// A comprehension binds its target in its own scope; `inner` cannot see
/// it, so `handler` there is still lib's function.
#[test]
fn comprehension_target_does_not_shadow_in_a_nested_function() {
    let r = run(&[
        (
            "pkg/main.py",
            "from lib import handler\n\ndef run(fn):\n    return fn()\n\ndef outer(items):\n    \
             names = [handler for handler in items]\n\n    def inner():\n        \
             return run(handler)\n\n    return inner, names\n",
        ),
        ("pkg/lib.py", "def handler():\n    return 1\n"),
    ]);
    let inner = nid(&r, "inner()", "main.py");
    assert!(indirect(&r).contains(&pair(inner, nid(&r, "handler()", "lib.py"))));
}
