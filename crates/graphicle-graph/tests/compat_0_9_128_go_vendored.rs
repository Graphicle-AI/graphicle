// Adapted from Graphify 0.9.128 (1310f9e8), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_go_qualified_resolution.py
//! A Go package under `vendor/` is imported by its path without the module
//! prefix: type references, exact call binding and imports_from reach it.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn go_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            go_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "go") {
            out.push(path);
        }
    }
}

fn ids(result: &Value, label: &str, suffix: &str) -> BTreeSet<String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["source_file"].as_str().unwrap_or("").ends_with(suffix)
                && n["label"]
                    .as_str()
                    .unwrap_or("")
                    .trim_matches(['.', '(', ')'])
                    == label
        })
        .map(|n| n["id"].as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn vendored_package_resolves_by_its_import_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("go.mod"), "module example.com/repro\n\ngo 1.22\n").unwrap();
    let lib = root.join("vendor/example.org/lib");
    fs::create_dir_all(&lib).unwrap();
    fs::write(
        lib.join("lib.go"),
        "package lib\n\ntype Store struct{}\n\nfunc Open() *Store { return nil }\n",
    )
    .unwrap();
    fs::write(
        root.join("app.go"),
        "package repro\n\nimport \"example.org/lib\"\n\ntype App struct{ store *lib.Store }\n\n\
         func Run() { lib.Open() }\n",
    )
    .unwrap();
    let mut paths = vec![];
    go_files(&root, &mut paths);
    paths.sort();
    let options = ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        parallel: false,
        ..Default::default()
    };
    let result = extract(&paths, &options).unwrap();
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap_or("").to_string(), n.clone()))
        .collect::<BTreeMap<_, _>>();
    let lib_file = "vendor/example.org/lib/lib.go";
    let store = ids(&result, "Store", lib_file);
    let open = ids(&result, "Open", lib_file);
    let app = ids(&result, "App", "app.go");
    let run = ids(&result, "Run", "app.go");
    let edges = result["edges"].as_array().unwrap();
    let has = |relation: &str, from: &BTreeSet<String>, to: &BTreeSet<String>| {
        edges.iter().any(|e| {
            e["relation"] == relation
                && from.contains(e["source"].as_str().unwrap_or(""))
                && to.contains(e["target"].as_str().unwrap_or(""))
        })
    };
    assert!(has("references", &app, &store), "{edges:?}");
    assert!(has("calls", &run, &open), "{edges:?}");
    let imported = edges
        .iter()
        .filter(|e| e["relation"] == "imports_from")
        .filter_map(|e| nodes.get(e["target"].as_str().unwrap_or("")))
        .map(|n| n["source_file"].as_str().unwrap_or("").to_string())
        .collect::<BTreeSet<_>>();
    assert!(
        imported.iter().any(|sf| sf.ends_with(lib_file)),
        "{imported:?}"
    );
}
