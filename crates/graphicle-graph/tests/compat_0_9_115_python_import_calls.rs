// Adapted from Graphify 0.9.115, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_python_external_import_calls.py
//! An explicit Python import must not fall back to an unrelated local name
//! (Graphify 0.9.115, #5229): a direct call of a name a module-level `from`
//! import binds reaches only that name in that module.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

struct Corpus {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Corpus {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
    fn options(&self) -> ExtractOptions {
        ExtractOptions {
            root: Some(self.root.clone()),
            cache_root: Some(self.root.join("out")),
            parallel: false,
            ..Default::default()
        }
    }
    fn extract(&self, paths: &[PathBuf]) -> Value {
        extract(paths, &self.options()).unwrap()
    }
}

type Call = (String, String, String, String);

/// `_calls`: `(caller label, callee label, callee file, confidence)`.
fn calls(result: &Value, context: &[Value]) -> BTreeSet<Call> {
    let nodes = context
        .iter()
        .chain(result["nodes"].as_array().unwrap())
        .map(|n| (n["id"].as_str().unwrap().to_string(), n))
        .collect::<BTreeMap<_, _>>();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            let source = nodes[e["source"].as_str().unwrap()];
            let target = nodes[e["target"].as_str().unwrap()];
            (
                text(&source["label"]),
                text(&target["label"]),
                text(&target["source_file"]),
                text(&e["confidence"]),
            )
        })
        .collect()
}

fn call(caller: &str, callee: &str, file: &str) -> Call {
    (
        caller.into(),
        callee.into(),
        file.into(),
        "EXTRACTED".into(),
    )
}

#[test]
fn external_import_does_not_call_same_named_local_symbol() {
    for (declaration, callee, definition) in [
        (
            "from sqlalchemy import text",
            "text",
            "def text(*args): pass\n",
        ),
        (
            "from sqlalchemy import text as render",
            "render",
            "def render(*args): pass\n",
        ),
        ("from rdflib import Graph", "Graph", "class Graph: pass\n"),
    ] {
        let c = Corpus::new();
        let caller = c.write(
            "app/migrate.py",
            &format!("{declaration}\n\ndef check():\n    return {callee}()\n"),
        );
        let target = c.write("tools/convert.py", definition);
        // Cold, then a warm AST cache hit.
        for _ in 0..2 {
            let result = c.extract(&[caller.clone(), target.clone()]);
            assert!(
                result["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n["source_file"] == "tools/convert.py")
            );
            assert!(calls(&result, &[]).is_empty(), "{declaration}");
        }
    }
}

#[test]
fn importing_another_symbol_from_decoy_module_is_not_call_evidence() {
    let c = Corpus::new();
    let caller = c.write(
        "app/migrate.py",
        "from sqlalchemy import text\nfrom tools.convert import helper\n\ndef check():\n    return text()\n",
    );
    let target = c.write("tools/convert.py", "def text(): pass\ndef helper(): pass\n");
    assert!(calls(&c.extract(&[caller, target]), &[]).is_empty());
}

#[test]
fn external_import_does_not_bind_to_an_unchanged_symbol() {
    let c = Corpus::new();
    let caller = c.write(
        "app/migrate.py",
        "from sqlalchemy import text\ndef check():\n    return text()\n",
    );
    let target = c.write("tools/convert.py", "def text(): pass\n");
    let original = c.extract(&[caller.clone(), target]);
    let context_nodes = original["nodes"].as_array().unwrap().clone();
    let result = extract(
        &[caller],
        &ExtractOptions {
            resolution_context_nodes: context_nodes.clone(),
            resolution_context_edges: original["edges"].as_array().unwrap().clone(),
            ..c.options()
        },
    )
    .unwrap();
    assert!(calls(&result, &context_nodes).is_empty());
}

#[test]
fn internal_import_still_resolves_to_its_declared_module() {
    for alias in ["text", "render"] {
        let c = Corpus::new();
        let caller = c.write(
            "app/migrate.py",
            &format!(
                "from tools.convert import text as {alias}\ndef check():\n    return {alias}()\n"
            ),
        );
        let target = c.write("tools/convert.py", "def text(): pass\n");
        let decoy = c.write("other.py", &format!("def {alias}(): pass\n"));
        assert_eq!(
            calls(&c.extract(&[caller, target, decoy]), &[]),
            BTreeSet::from([call("check()", "text()", "tools/convert.py")]),
            "{alias}"
        );
    }
}

#[test]
fn local_definition_can_shadow_external_import() {
    let c = Corpus::new();
    let caller = c.write(
        "app/migrate.py",
        "from sqlalchemy import text\ndef check():\n    def text(): return 1\n    return text()\n",
    );
    let decoy = c.write("other.py", "def text(): pass\n");
    assert_eq!(
        calls(&c.extract(&[caller, decoy]), &[]),
        BTreeSet::from([call("check()", "text()", "app/migrate.py")])
    );
}

#[test]
fn internal_import_in_classmethod_is_preserved() {
    let c = Corpus::new();
    let caller = c.write(
        "app/migrate.py",
        "from tools.convert import text as render\nclass Runner:\n    @classmethod\n    def check(cls):\n        return render()\n",
    );
    let target = c.write("tools/convert.py", "def text(): pass\n");
    assert_eq!(
        calls(&c.extract(&[caller, target]), &[]),
        BTreeSet::from([call(".check()", "text()", "tools/convert.py")])
    );
}

#[test]
fn function_local_import_shadows_module_alias() {
    let c = Corpus::new();
    let caller = c.write(
        "app/migrate.py",
        "from original import text as render\ndef check():\n    from replacement import text as render\n    return render()\n",
    );
    let original = c.write("original.py", "def text(): pass\n");
    let replacement = c.write("replacement.py", "def text(): pass\n");
    assert_eq!(
        calls(&c.extract(&[caller, original, replacement]), &[]),
        BTreeSet::from([call("check()", "text()", "replacement.py")])
    );
}

/// Graphify 0.9.124 (12c1e9f9, review of #5428): a call inside a nested
/// function, to a name its enclosing function imported, does not bind to
/// the same-named definition of this file.
#[test]
fn nested_function_call_does_not_bind_to_same_file_definition() {
    let c = Corpus::new();
    c.write("pkg/__init__.py", "");
    let helper = c.write("pkg/helper.py", "def run(): pass\n");
    let module = c.write(
        "pkg/mod.py",
        "def run(): pass\n\n\
         def outer():\n\
         \x20   from .helper import run\n\
         \x20   def inner():\n\
         \x20       run()\n\
         \x20   return inner\n",
    );
    let result = c.extract(&[module, helper]);
    let calls = calls(&result, &[]);
    assert!(
        calls
            .iter()
            .any(|(_, target, path, _)| target == "run()" && path == "pkg/helper.py"),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|(_, target, path, _)| target == "run()" && path == "pkg/mod.py"),
        "{calls:?}"
    );
}

/// Graphify 0.9.124 (12c1e9f9): an import inside a function of a package
/// `__init__.py` is no package re-export.
#[test]
fn function_local_import_is_not_a_package_reexport() {
    let c = Corpus::new();
    let init = c.write(
        "pkg/__init__.py",
        "def setup():\n    from .helper import run\n    return run\n",
    );
    let helper = c.write("pkg/helper.py", "def run(): pass\n");
    let consumer = c.write("app.py", "from pkg import run\ndef main():\n    run()\n");
    let result = c.extract(&[consumer, helper, init]);
    assert_eq!(calls(&result, &[]), BTreeSet::new());
}
