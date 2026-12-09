// Adapted from Graphify 0.9.127 (4cb0331c, #5727), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_py_incremental_shadowing_module.py
//! An added Python module or package must re-resolve unchanged package
//! importers: `from pkg import mod` resolves onto `pkg/__init__.py` until
//! `pkg/mod.py` is added, and `pkg.py` is shadowed by an added
//! `pkg/__init__.py`. Each case compares the incremental graph with a fresh
//! full build of the same tree.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn cli(project: &Path, command: &str) {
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
    let links = graph.get("links").or_else(|| graph.get("edges")).unwrap();
    let edges = links
        .as_array()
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

type Files = &'static [(&'static str, &'static str)];

const CASES: [(&str, Files, Files); 6] = [
    (
        "submodule-in-package",
        &[
            ("pkg/__init__.py", ""),
            (
                "b.py",
                "from pkg import mod\n\ndef g():\n    return mod.f()\n",
            ),
        ],
        &[("pkg/mod.py", "def f():\n    return 1\n")],
    ),
    (
        "subpackage-in-package",
        &[
            ("pkg/__init__.py", ""),
            (
                "b.py",
                "from pkg import sub\n\ndef g():\n    return sub.f()\n",
            ),
        ],
        &[("pkg/sub/__init__.py", "def f():\n    return 1\n")],
    ),
    (
        "relative-import-in-package",
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/a.py",
                "from . import mod\n\ndef g():\n    return mod.f()\n",
            ),
        ],
        &[("pkg/mod.py", "def f():\n    return 1\n")],
    ),
    (
        "init-imports-added-submodule",
        &[(
            "pkg/__init__.py",
            "from . import mod\n\ndef g():\n    return mod.f()\n",
        )],
        &[("pkg/mod.py", "def f():\n    return 1\n")],
    ),
    (
        "package-shadows-module-file",
        &[
            ("pkg.py", "def f():\n    return 2\n"),
            ("b.py", "from pkg import f\n\ndef g():\n    return f()\n"),
        ],
        &[("pkg/__init__.py", "def f():\n    return 1\n")],
    ),
    (
        "nested-submodule-in-subpackage",
        &[
            ("pkg/__init__.py", ""),
            ("pkg/sub/__init__.py", ""),
            (
                "b.py",
                "from pkg.sub import mod\n\ndef g():\n    return mod.f()\n",
            ),
        ],
        &[("pkg/sub/mod.py", "def f():\n    return 1\n")],
    ),
];

#[test]
fn importer_follows_added_python_module_or_package() {
    for command in ["extract", "update"] {
        for (case, before, added) in CASES {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write(&incremental, before);
            cli(&incremental, command);
            write(&incremental, added);
            cli(&incremental, command);
            let full = base.join("full");
            write(&full, before);
            write(&full, added);
            cli(&full, command);
            let (inc_nodes, inc_edges) = shape(&incremental);
            let (full_nodes, full_edges) = shape(&full);
            assert_eq!(
                inc_edges,
                full_edges,
                "{command} {case}: only incremental {:?}; only full {:?}",
                inc_edges.difference(&full_edges).collect::<Vec<_>>(),
                full_edges.difference(&inc_edges).collect::<Vec<_>>()
            );
            assert_eq!(inc_nodes, full_nodes, "{command} {case}");
        }
    }
}

/// (added file, `pkg/__init__.py` body, whether `pkg/mod.py` is already in
/// the stored graph, expected importers).
type Selection = (&'static str, &'static str, bool, &'static [&'static str]);

#[test]
fn py_shadowed_importers_selection() {
    let cases: [Selection; 7] = [
        ("pkg/mod.py", "", false, &["b.py"]),
        ("pkg/sub/__init__.py", "", false, &["b.py"]),
        (
            "pkg/mod.py",
            "from . import mod\n",
            false,
            &["b.py", "pkg/__init__.py"],
        ),
        // Already in the stored graph: an ordinary edit.
        ("pkg/mod.py", "", true, &[]),
        ("other/mod.py", "", false, &[]),
        ("pkg/mod.ts", "", false, &[]),
        // Shadows mod.py.
        ("mod/__init__.py", "", false, &["plain.py"]),
    ];
    for (added, init_body, stored_mod, expected) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let files = [
            ("pkg/__init__.py", init_body),
            ("mod.py", "def m():\n    return 1\n"),
            ("b.py", "from pkg import mod\n"),
            ("plain.py", "from mod import m\n"),
            (added, ""),
        ];
        write(&root, &files);
        let identity = |source: &str| -> Option<String> {
            let path = Path::new(source);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                root.join(path)
            };
            Some(
                path.canonicalize()
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/"),
            )
        };
        let mut nodes = vec![
            json!({"id": "pkg_init", "source_file": "pkg/__init__.py"}),
            json!({"id": "mod", "source_file": "mod.py"}),
            json!({"id": "b", "source_file": "b.py"}),
            json!({"id": "plain", "source_file": "plain.py"}),
        ];
        if stored_mod {
            nodes.push(json!({"id": "pkg_mod", "source_file": "pkg/mod.py"}));
        }
        let edges = vec![
            json!({"source": "b", "target": "pkg_init", "relation": "imports_from",
                   "source_file": "b.py"}),
            json!({"source": "plain", "target": "mod", "relation": "imports_from",
                   "source_file": "plain.py"}),
        ];
        let mut rels = files.iter().map(|(rel, _)| *rel).collect::<Vec<_>>();
        rels.sort();
        rels.dedup();
        let code_files = rels
            .iter()
            .map(|rel| root.join(rel))
            .collect::<Vec<PathBuf>>();
        let found = graphicle::watch::py_shadowed_importers(
            &[root.join(added)],
            &code_files,
            &nodes,
            &edges,
            &identity,
            &|_| false,
        );
        let mut got = found
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect::<Vec<_>>();
        got.sort();
        assert_eq!(got, expected.to_vec(), "{added} {init_body:?} {stored_mod}");
    }
}
