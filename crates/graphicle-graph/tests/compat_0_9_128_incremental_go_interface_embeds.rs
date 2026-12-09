// Adapted from Graphify 0.9.128 (c4aa7646), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_incremental_go_interface_embeds.py
//! Go interface dispatch must match a full build on an incremental run: an
//! interface that embeds another requires the embedded methods too, so the
//! resolver context carries `embeds` edges and type-set constraints.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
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

fn shape(project: &Path, command: &str) -> Shape {
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let links = graph.get("links").or_else(|| graph.get("edges")).unwrap();
    let edges: BTreeSet<(String, String, String)> = links
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (text(&e["source"]), text(&e["target"]), text(&e["relation"])))
        .collect();
    let mut nodes: BTreeSet<String> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| text(&n["id"]))
        .collect();
    if command == "extract" {
        // A repeated extract keeps a sourceless stub nothing references any
        // more (#5726); such orphans are left out, as upstream does.
        let linked = edges
            .iter()
            .flat_map(|(s, t, _)| [s.clone(), t.clone()])
            .collect::<BTreeSet<_>>();
        for n in graph["nodes"].as_array().unwrap() {
            let id = text(&n["id"]);
            if n["source_file"].as_str().is_none_or(|s| s.is_empty()) && !linked.contains(&id) {
                nodes.remove(&id);
            }
        }
    }
    (nodes, edges)
}

/// Write `files`; a `None` text deletes the file.
fn apply(root: &Path, files: &[(&str, Option<&str>)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        match text {
            None => fs::remove_file(&path).unwrap(),
            Some(text) => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
        }
    }
}

const TREE: &[(&str, &str)] = &[
    ("go.mod", "module ex\n\ngo 1.21\n"),
    (
        "iface.go",
        "package ex\n\ntype Reader interface{ Read() }\n\ntype ReadWriter interface {\n\tReader\n\tWrite()\n}\n",
    ),
    (
        "w.go",
        "package ex\n\ntype OnlyWrite struct{}\n\nfunc (OnlyWrite) Write() {}\n",
    ),
    (
        "rw.go",
        "package ex\n\ntype Both struct{}\n\nfunc (Both) Read() {}\n\nfunc (Both) Write() {}\n",
    ),
];

#[test]
fn go_dispatch_matches_a_full_build() {
    let cases: [(&str, (&str, &str)); 3] = [
        (
            "go-edit-implementer-file",
            (
                "w.go",
                "package ex\n\ntype OnlyWrite struct{}\n\nfunc (OnlyWrite) Write() {}\n// edited\n",
            ),
        ),
        // The edit makes OnlyWrite satisfy ReadWriter through the embedded
        // Reader.
        (
            "go-implementer-gains-embedded-method",
            (
                "w.go",
                "package ex\n\ntype OnlyWrite struct{}\n\nfunc (OnlyWrite) Read() {}\n\nfunc (OnlyWrite) Write() {}\n",
            ),
        ),
        // The edit drops the embedded method, so Both no longer satisfies
        // ReadWriter.
        (
            "go-implementer-loses-embedded-method",
            (
                "rw.go",
                "package ex\n\ntype Both struct{}\n\nfunc (Both) Write() {}\n",
            ),
        ),
    ];
    for command in ["extract", "update"] {
        for (case, (changed, text)) in cases {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let before = TREE.iter().map(|(r, t)| (*r, Some(*t))).collect::<Vec<_>>();
            // Go ids fold in the package directory name, so both trees use one.
            let incremental = base.join("incremental/ex");
            apply(&incremental, &before);
            cli(&incremental, command);
            apply(&incremental, &[(changed, Some(text))]);
            cli(&incremental, command);
            let mut merged: BTreeMap<&str, &str> = TREE.iter().copied().collect();
            merged.insert(changed, text);
            let full = base.join("full/ex");
            apply(
                &full,
                &merged
                    .into_iter()
                    .map(|(r, t)| (r, Some(t)))
                    .collect::<Vec<_>>(),
            );
            cli(&full, command);
            let (inc_nodes, inc_edges) = shape(&incremental, command);
            let (full_nodes, full_edges) = shape(&full, command);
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
