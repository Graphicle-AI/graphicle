// Adapted from Graphify 0.9.127 (854177ed, #5731), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_js_require_in_expression.py
//! A CommonJS `require('./m')` outside a `const`/`let`/`var` declaration is
//! still an import of `./m`: an array element, a call argument, an object
//! value, an assignment's right side, a bare statement or a function's
//! return value. A computed specifier, `require.resolve(...)` and
//! `obj.require(...)` give no edge.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn module(root: &Path, name: &str) -> PathBuf {
    write(
        &root.join(name),
        &format!("module.exports = {{ name: '{name}' }};\n"),
    )
}

fn run(root: &Path, files: &[PathBuf]) -> Value {
    let options = ExtractOptions {
        cache_root: Some(root.to_path_buf()),
        ..Default::default()
    };
    extract(files, &options).unwrap()
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// (source node id, target file name) for every imports_from edge.
fn imports_from(result: &Value) -> Vec<(String, String)> {
    let file_of = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or("").to_string(),
                n["source_file"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "imports_from")
        .map(|e| {
            let target = e["target_file"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    file_of
                        .get(e["target"].as_str().unwrap_or(""))
                        .cloned()
                        .unwrap_or_default()
                });
            (
                e["source"].as_str().unwrap_or("").to_string(),
                file_name(&target),
            )
        })
        .collect()
}

fn node_id(result: &Value, keep: impl Fn(&Value) -> bool) -> String {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| keep(n))
        .and_then(|n| n["id"].as_str())
        .expect("node")
        .to_string()
}

fn file_nid(result: &Value, name: &str) -> String {
    node_id(result, |n| {
        file_name(n["source_file"].as_str().unwrap_or("")) == name && n["label"] == name
    })
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn require_in_an_array_literal_is_an_import() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![module(&root, "a.cjs"), module(&root, "b.cjs")];
    files.push(write(
        &root.join("main.cjs"),
        "const one = require('./a.cjs');\nconst rules = [\n  require('./b.cjs'),\n];\n\
         module.exports = { one, rules };\n",
    ));
    let result = run(&root, &files);
    let main = file_nid(&result, "main.cjs");
    assert!(imports_from(&result).contains(&pair(&main, "b.cjs")));
}

#[test]
fn require_anywhere_in_a_module_level_expression_is_an_import() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let names = ["c.cjs", "d.cjs", "e.cjs", "f.cjs", "g.cjs"];
    let mut files = names.iter().map(|n| module(&root, n)).collect::<Vec<_>>();
    files.push(write(
        &root.join("main.cjs"),
        "require('./c.cjs');\nuse(require('./d.cjs'));\nmodule.exports.e = require('./e.cjs');\n\
         const o = { f: require('./f.cjs') };\nlet g; g = require('./g.cjs').value;\n\
         function use() {}\nmodule.exports.o = o;\n",
    ));
    let result = run(&root, &files);
    let main = file_nid(&result, "main.cjs");
    let imports = imports_from(&result);
    for name in names {
        assert!(imports.contains(&pair(&main, name)), "{name}: {imports:?}");
    }
}

#[test]
fn require_returned_from_a_function_belongs_to_the_function() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![module(&root, "h.cjs")];
    files.push(write(
        &root.join("main.cjs"),
        "function lazy() { return require('./h.cjs'); }\nmodule.exports = { lazy };\n",
    ));
    let result = run(&root, &files);
    let lazy = node_id(&result, |n| n["label"] == "lazy()");
    assert!(imports_from(&result).contains(&pair(&lazy, "h.cjs")));
}

/// The declared forms keep their single edge; the new pass adds no second
/// one for the same call.
#[test]
fn declared_require_still_gives_exactly_one_edge() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![module(&root, "a.cjs"), module(&root, "b.cjs")];
    files.push(write(
        &root.join("main.cjs"),
        "const a = require('./a.cjs');\nconst v = require('./b.cjs').value;\n\
         function f() { const a2 = require('./a.cjs'); return a2; }\n\
         module.exports = { a, v, f };\n",
    ));
    let result = run(&root, &files);
    let main = file_nid(&result, "main.cjs");
    let f = node_id(&result, |n| n["label"] == "f()");
    let imports = imports_from(&result);
    let count = |p: (String, String)| imports.iter().filter(|i| **i == p).count();
    assert_eq!(count(pair(&main, "a.cjs")), 1, "{imports:?}");
    assert_eq!(count(pair(&main, "b.cjs")), 1, "{imports:?}");
    assert_eq!(count(pair(&f, "a.cjs")), 1, "{imports:?}");
}

/// A computed specifier, `require.resolve(...)` and `obj.require(...)` name
/// no module that can be known.
#[test]
fn require_without_a_literal_or_on_a_member_gives_no_edge() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut files = vec![module(&root, "a.cjs")];
    files.push(write(
        &root.join("main.cjs"),
        "const name = './a.cjs';\nconst mods = [require(name)];\n\
         const where = [require.resolve('./a.cjs')];\nconst loader = { require() {} };\n\
         const viaObj = [loader.require('./a.cjs')];\nmodule.exports = { mods, where, viaObj };\n",
    ));
    let result = run(&root, &files);
    let main = file_nid(&result, "main.cjs");
    assert!(!imports_from(&result).contains(&pair(&main, "a.cjs")));
}
