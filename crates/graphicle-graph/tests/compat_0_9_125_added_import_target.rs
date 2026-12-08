// Adapted from Graphify 0.9.125 (b2b8ab4f, #5651), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_incremental_added_import_target.py
//! An incremental run must re-resolve the unchanged importers of a file that
//! was just added: an importer extracted before the file existed holds an
//! unresolved-import placeholder (`a`, `ref_m`, `go_pkg_ex_p`) a full build
//! no longer mints. Each case compares the incremental graph with a fresh
//! full build of the same tree.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn write(root: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn run(project: &Path, command: &str) {
    let path = project.to_string_lossy().into_owned();
    let args: Vec<String> = match command {
        "update" => vec!["update".into(), path],
        _ => vec![
            "extract".into(),
            path,
            "--code-only".into(),
            "--no-cluster".into(),
        ],
    };
    let out = graphicle::cli::run(&args);
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
}

type Shape = (BTreeSet<String>, BTreeSet<(String, String, String)>);

fn shape(project: &Path) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let s = |v: &Value| {
        v.as_str()
            .map(str::to_string)
            .unwrap_or_else(|| v.to_string())
    };
    let nodes = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| s(&n["id"]))
        .collect();
    let edges = graph
        .get("links")
        .or_else(|| graph.get("edges"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .map(|e| (s(&e["source"]), s(&e["target"]), s(&e["relation"])))
        .collect();
    (nodes, edges)
}

type Case = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static [(&'static str, &'static str)],
);

const CASES: [Case; 7] = [
    (
        // A plain `use crate::m::f;` placeholders on the item it binds
        // (`f`, the name `main` later calls), not the module (`m`), so the
        // added file's module name never appears in the placeholder's id
        // (Graphify 0.9.127, 2c9af46b, #5725).
        "rust",
        &[(
            "src/main.rs",
            "mod m;\nuse crate::m::f;\nfn main() { f(); }\n",
        )],
        &[("src/m.rs", "pub fn f() {}\n")],
    ),
    (
        "go",
        &[
            ("go.mod", "module ex\n\ngo 1.21\n"),
            (
                "main.go",
                "package main\n\nimport \"ex/p\"\n\nfunc main() { p.P() }\n",
            ),
        ],
        &[("p/p.go", "package p\n\nfunc P() int { return 1 }\n")],
    ),
    (
        "python",
        &[(
            "b.py",
            "import os\nfrom a import f\n\ndef g():\n    return f()\n",
        )],
        &[("a.py", "def f():\n    return 1\n")],
    ),
    (
        "typescript",
        &[(
            "app/n.ts",
            "import fastify from 'fastify';\nimport { m } from './m';\nexport function n() { return m() + fastify(); }\n",
        )],
        &[("app/m.ts", "export function m() { return 1; }\n")],
    ),
    (
        "typescript-declaration",
        &[(
            "app.ts",
            "import { A } from './api';\nexport function main(): A { return { x: 1 }; }\n",
        )],
        &[("api.d.ts", "export interface A { x: number }\n")],
    ),
    (
        "typescript-declaration-index",
        &[(
            "app.ts",
            "import { A } from './types';\nexport function main(): A { return { x: 1 }; }\n",
        )],
        &[("types/index.d.ts", "export interface A { x: number }\n")],
    ),
    (
        "typescript-index",
        &[(
            "app.ts",
            "import { x } from './lib';\nexport function main() { return x(); }\n",
        )],
        &[("lib/index.ts", "export function x() { return 1; }\n")],
    ),
];

#[test]
fn unchanged_importer_links_to_added_file() {
    for command in ["extract", "update"] {
        for (case, importer, target) in CASES {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write(&incremental, importer);
            run(&incremental, command);
            write(&incremental, target);
            run(&incremental, command);
            let full = base.join("full");
            write(&full, importer);
            write(&full, target);
            run(&full, command);
            let (inc_nodes, inc_edges) = shape(&incremental);
            let (full_nodes, full_edges) = shape(&full);
            assert_eq!(
                inc_nodes,
                full_nodes,
                "{command} {case}: only incremental {:?}; only full {:?}",
                inc_nodes.difference(&full_nodes).collect::<Vec<_>>(),
                full_nodes.difference(&inc_nodes).collect::<Vec<_>>()
            );
            assert_eq!(
                inc_edges,
                full_edges,
                "{command} {case}: only incremental {:?}; only full {:?}",
                inc_edges.difference(&full_edges).collect::<Vec<_>>(),
                full_edges.difference(&inc_edges).collect::<Vec<_>>()
            );
        }
    }
}

/// The added-file matcher against a stored graph of three importers.
fn partners(added: &str) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let files = [
        "src/uses_lib.py",
        "src/uses_src.py",
        "src/uses_util.py",
        added,
    ];
    for rel in files {
        write(&root, &[(rel, "")]);
    }
    let identity = |source: &str| -> Option<String> {
        let p = Path::new(source);
        let p = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        Some(p.canonicalize().unwrap_or(p).to_string_lossy().into_owned())
    };
    let nodes = vec![
        json!({"id": "src_uses_lib", "source_file": "src/uses_lib.py"}),
        json!({"id": "src_uses_src", "source_file": "src/uses_src.py"}),
        json!({"id": "src_uses_util", "source_file": "src/uses_util.py"}),
        json!({"id": "lib_helpers", "source_file": ""}),
        json!({"id": "src_core", "source_file": ""}),
        json!({"id": "util", "source_file": ""}),
    ];
    let edges = vec![
        json!({"source": "src_uses_lib", "target": "lib_helpers", "relation": "imports_from", "source_file": "src/uses_lib.py", "_origin": "ast"}),
        json!({"source": "src_uses_src", "target": "src_core", "relation": "imports_from", "source_file": "src/uses_src.py", "_origin": "ast"}),
        json!({"source": "src_uses_util", "target": "util", "relation": "imports", "source_file": "src/uses_util.py", "_origin": "ast"}),
    ];
    let code: Vec<PathBuf> = files.iter().map(|rel| root.join(rel)).collect();
    let found = graphicle::watch::added_import_partners(
        &[root.join(added)],
        &code,
        &nodes,
        &edges,
        &identity,
        &|_| false,
    );
    let mut out: Vec<String> = found
        .iter()
        .map(|p| {
            p.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    out.sort();
    out
}

#[test]
fn added_file_widens_only_importers_whose_placeholder_names_it() {
    for (added, expected) in [
        // A common directory name in the added file's path widens nothing.
        ("src/zeta.py", vec![]),
        ("lib/zeta.py", vec![]),
        ("src/lib/zeta.py", vec![]),
        // The stem that ends a placeholder id does.
        ("lib/helpers.py", vec!["src/uses_lib.py"]),
        ("src/core.py", vec!["src/uses_src.py"]),
        ("tools/util.py", vec!["src/uses_util.py"]),
        // A directory module matches on its directory.
        ("src/core/__init__.py", vec!["src/uses_src.py"]),
        // A stem only in the middle of an id does not.
        ("other/lib.py", vec![]),
    ] {
        assert_eq!(partners(added), expected, "{added}");
    }
}
