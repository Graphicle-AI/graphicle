// Adapted from Graphify 0.9.126 (bd562d55, #5722), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_incremental_added_module_cache.py
//! An unchanged importer re-extracted because a neighbour changed is parsed
//! again, not served from its AST cache entry, so the incremental graph
//! matches a full build.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn run(project: &Path, command: &str) {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

type Shape = (BTreeSet<String>, BTreeSet<(String, String, String)>);

fn shape(project: &Path) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| text(&n["id"]))
        .collect();
    let edges = graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect();
    (nodes, edges)
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

/// Files written into a tree: (relative path, text).
type Files<'a> = &'a [(&'a str, &'a str)];

const IMPORTER: &str = "from pkg.mod import f\n\ndef g():\n    return f()\n";
const MODULE: &str = "def f():\n    return 1\n";

#[test]
fn importer_of_added_module_matches_full_build() {
    let cases: [(&str, Files, Files); 2] = [
        (
            "package-module",
            &[("b.py", IMPORTER)],
            &[("pkg/mod/__init__.py", MODULE)],
        ),
        (
            "base-class",
            &[(
                "b.py",
                "from a import A\n\nclass B(A):\n    def m(self):\n        return self.n()\n",
            )],
            &[("a.py", "class A:\n    def n(self):\n        return 1\n")],
        ),
    ];
    for (case, importer, module) in cases {
        for command in ["extract", "update"] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write(&incremental, importer);
            run(&incremental, command);
            write(&incremental, module);
            run(&incremental, command);
            let full = base.join("full");
            write(&full, importer);
            write(&full, module);
            run(&full, command);
            let ((inc_nodes, inc_edges), (full_nodes, full_edges)) =
                (shape(&incremental), shape(&full));
            assert_eq!(
                inc_edges,
                full_edges,
                "{case} {command}: only incremental {:?}; only full {:?}",
                inc_edges.difference(&full_edges).collect::<Vec<_>>(),
                full_edges.difference(&inc_edges).collect::<Vec<_>>()
            );
            // A repeated `extract` also keeps the orphaned base-class stub
            // upstream (#5726), which the cache does not cause.
            if !(case == "base-class" && command == "extract") {
                assert_eq!(inc_nodes, full_nodes, "{case} {command}");
            }
        }
    }
}

fn import_targets(result: &Value) -> BTreeSet<String> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "imports_from")
        .map(|e| e["target"].as_str().unwrap_or("").to_string())
        .collect()
}

/// `refresh_paths` parses the file instead of replaying its cache entry.
/// Upstream also asserts that the run without it replays the stale
/// placeholder; that records the defect, not the behaviour, and is left out.
#[test]
fn refresh_paths_skips_the_cache_hit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, &[("b.py", IMPORTER)]);
    let importer = root.join("b.py");
    let options = |refresh: Vec<std::path::PathBuf>| ExtractOptions {
        root: Some(root.clone()),
        cache_root: Some(root.clone()),
        parallel: false,
        refresh_paths: refresh,
        ..Default::default()
    };
    extract(std::slice::from_ref(&importer), &options(vec![])).unwrap();
    write(&root, &[("pkg/mod/__init__.py", MODULE)]);
    let module = root.join("pkg/mod/__init__.py");
    let refreshed = extract(
        &[importer.clone(), module],
        &options(vec![importer.clone()]),
    )
    .unwrap();
    let targets = import_targets(&refreshed);
    assert!(!targets.contains("pkg_mod"), "{targets:?}");
    assert!(targets.contains("pkg_mod_init"), "{targets:?}");
}
