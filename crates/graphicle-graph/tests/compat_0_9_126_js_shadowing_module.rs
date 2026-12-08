// Adapted from Graphify 0.9.126 (340ca1c1, #5724), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_js_incremental_shadowing_module.py
//! An added JS/TS file that takes over an import re-resolves its unchanged
//! importers: each incremental graph matches a full build of the same tree.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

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

const USE_INDEX: &str = "import { a } from './index';\nexport function u() { return a(); }\n";

type Files = &'static [(&'static str, &'static str)];

const CASES: &[(&str, Files, Files)] = &[
    (
        "index-ts-over-js",
        &[
            ("src/index.js", "export function b() { return 2; }\n"),
            ("src/use.ts", USE_INDEX),
        ],
        &[(
            "src/index.ts",
            "export function a(): number { return 1; }\n",
        )],
    ),
    (
        "ts-over-js",
        &[
            ("m.js", "export function m() { return 2; }\n"),
            (
                "app.ts",
                "import { m } from './m';\nexport function main() { return m(); }\n",
            ),
        ],
        &[("m.ts", "export function m(): number { return 1; }\n")],
    ),
    (
        "ts-over-spelled-js",
        &[
            ("m.js", "export function m() { return 2; }\n"),
            (
                "app.ts",
                "import { m } from './m.js';\nexport function main() { return m(); }\n",
            ),
        ],
        &[("m.ts", "export function m(): number { return 1; }\n")],
    ),
    (
        "file-over-directory-index",
        &[
            ("lib/index.ts", "export function x() { return 2; }\n"),
            (
                "app.ts",
                "import { x } from './lib';\nexport function main() { return x(); }\n",
            ),
        ],
        &[("lib.ts", "export function x(): number { return 1; }\n")],
    ),
];

#[test]
fn importer_follows_added_file_that_takes_over_its_import() {
    for (case, before, added) in CASES {
        for command in ["extract", "update"] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write(&incremental, before);
            run(&incremental, command);
            write(&incremental, added);
            run(&incremental, command);
            let full = base.join("full");
            write(&full, before);
            write(&full, added);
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
            assert_eq!(inc_nodes, full_nodes, "{case} {command}");
        }
    }
}

#[test]
fn added_file_selects_only_importers_of_the_same_import_path() {
    for (added, expected) in [
        ("src/index.ts", vec!["src/use.ts"]),
        ("src.ts", vec!["src/use.ts"]),
        ("src/other.ts", vec![]),
        ("other/index.ts", vec![]),
        ("src/index.py", vec![]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(
            &root,
            &[
                ("src/index.js", ""),
                ("src/use.ts", ""),
                ("src/plain.ts", ""),
                (added, ""),
            ],
        );
        let identity = |source: &str| {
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
        let nodes = vec![
            json!({"id": "src_index", "source_file": "src/index.js"}),
            json!({"id": "src_use", "source_file": "src/use.ts"}),
            json!({"id": "src_plain", "source_file": "src/plain.ts"}),
        ];
        let edges = vec![
            json!({"source": "src_use", "target": "src_index", "relation": "imports_from",
                   "source_file": "src/use.ts"}),
            json!({"source": "src_plain", "target": "ref_react", "relation": "imports_from",
                   "source_file": "src/plain.ts"}),
        ];
        let code_files: Vec<PathBuf> = ["src/index.js", "src/use.ts", "src/plain.ts", added]
            .iter()
            .map(|rel| root.join(rel))
            .collect();
        let found = graphicle::watch::js_shadowed_importers(
            &[root.join(added)],
            &code_files,
            &nodes,
            &edges,
            &identity,
            &|_| false,
        );
        let got: Vec<String> = found
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(got, expected, "{added}");
    }
}
