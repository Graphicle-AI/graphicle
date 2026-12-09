// Adapted from Graphify 0.9.128 (9e1ea4f0), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_incremental_partner_collision_closure.py
//! A file the incremental widening adds (an importer re-extracted for a
//! deleted module) is re-extracted with its id-collision twin, so it keeps
//! the salted ids a full build gives.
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

/// x/core and y/core both declare `Event`, so both ids are salted. x/core
/// is re-extracted only because the package it imports is deleted.
const BEFORE: &[(&str, &str)] = &[
    ("go.mod", "module ex\n\ngo 1.21\n"),
    ("dep/dep.go", "package dep\n\nfunc X() int { return 1 }\n"),
    (
        "x/core/types.go",
        "package core\n\nimport \"ex/dep\"\n\ntype Event struct{}\n\nfunc Run() int { return dep.X() }\n",
    ),
    ("y/core/event.go", "package core\n\ntype Event struct{}\n"),
];

#[test]
fn widened_partner_keeps_its_salted_ids() {
    for command in ["extract", "update"] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let before = BEFORE
            .iter()
            .map(|(r, t)| (*r, Some(*t)))
            .collect::<Vec<_>>();
        let incremental = base.join("incremental/ex");
        apply(&incremental, &before);
        cli(&incremental, command);
        apply(&incremental, &[("dep/dep.go", None)]);
        cli(&incremental, command);
        let full = base.join("full/ex");
        apply(
            &full,
            &before
                .iter()
                .filter(|(r, _)| *r != "dep/dep.go")
                .copied()
                .collect::<Vec<_>>(),
        );
        cli(&full, command);
        let (inc_nodes, inc_edges) = shape(&incremental, command);
        let (full_nodes, full_edges) = shape(&full, command);
        assert_eq!(
            inc_edges,
            full_edges,
            "{command}: only incremental {:?}; only full {:?}",
            inc_edges.difference(&full_edges).collect::<Vec<_>>(),
            full_edges.difference(&inc_edges).collect::<Vec<_>>()
        );
        assert_eq!(
            inc_nodes,
            full_nodes,
            "{command}: only incremental {:?}; only full {:?}",
            inc_nodes.difference(&full_nodes).collect::<Vec<_>>(),
            full_nodes.difference(&inc_nodes).collect::<Vec<_>>()
        );
    }
}
