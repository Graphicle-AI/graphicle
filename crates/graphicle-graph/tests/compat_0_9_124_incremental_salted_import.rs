// Adapted from Graphify 0.9.124 (1e44659e), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_incremental_import_salted_target.py
//! An update that re-extracts only an importer keeps its import on the
//! salted file id a full build gives the imported file: `foo.c` and `foo.h`
//! both yield the file id `foo`, so a full build salts them apart.
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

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

fn touch(path: &Path) {
    let text = fs::read_to_string(path).unwrap();
    fs::write(path, format!("{text}// touched\n")).unwrap();
}

/// (name, files, importer).
type Tree<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);

#[test]
fn update_of_importer_keeps_salted_import_target() {
    let trees: [Tree; 3] = [
        (
            "c",
            vec![
                ("foo.h", "int foo(void);\n"),
                ("foo.c", "#include \"foo.h\"\nint foo(void) { return 1; }\n"),
                (
                    "main.c",
                    "#include \"foo.h\"\nint main(void) { return foo(); }\n",
                ),
            ],
            "main.c",
        ),
        (
            "cpp",
            vec![
                ("w.hpp", "int w();\n"),
                ("w.cpp", "#include \"w.hpp\"\nint w() { return 1; }\n"),
                ("m.cpp", "#include \"w.hpp\"\nint main() { return w(); }\n"),
            ],
            "m.cpp",
        ),
        (
            "ts",
            vec![
                (
                    "src/index.ts",
                    "export function a(): number { return 1; }\n",
                ),
                ("src/index.js", "export function b() { return 2; }\n"),
                (
                    "src/use.ts",
                    "import { a } from './index';\nexport function u() { return a(); }\n",
                ),
            ],
            "src/use.ts",
        ),
    ];
    for (tree, files, importer) in &trees {
        for command in ["extract", "update"] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let incremental = base.join("incremental");
            write(&incremental, files);
            cli(&incremental, command);
            touch(&incremental.join(importer));
            cli(&incremental, command);
            let full = base.join("full");
            write(&full, files);
            touch(&full.join(importer));
            cli(&full, command);
            let (inc_nodes, inc_edges) = shape(&incremental);
            let (full_nodes, full_edges) = shape(&full);
            assert_eq!(
                inc_nodes,
                full_nodes,
                "{tree} {command}: only in update {:?}; only in full {:?}",
                inc_nodes.difference(&full_nodes).collect::<Vec<_>>(),
                full_nodes.difference(&inc_nodes).collect::<Vec<_>>()
            );
            assert_eq!(
                inc_edges,
                full_edges,
                "{tree} {command}: only in update {:?}; only in full {:?}",
                inc_edges.difference(&full_edges).collect::<Vec<_>>(),
                full_edges.difference(&inc_edges).collect::<Vec<_>>()
            );
        }
    }
}
