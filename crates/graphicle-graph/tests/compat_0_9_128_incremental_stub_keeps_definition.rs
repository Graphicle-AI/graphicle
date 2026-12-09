// Adapted from Graphify 0.9.128 (5c5fbe0b), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_incremental_stub_keeps_definition.py
//! A re-extracted file can mint the id of a type declared in an unchanged
//! file: a stub for a qualified reference, or a Go type it only declares
//! methods on. A full build keeps the declaration; an incremental run must
//! too, for the resolvers and in the graph.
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

type Files = &'static [(&'static str, &'static str)];

#[test]
fn definition_survives_a_same_id_stub() {
    let cases: [(&str, Files, Files); 5] = [
        (
            "go-edit-referencing-file",
            &[
                ("go.mod", "module ex\n\ngo 1.21\n"),
                (
                    "v1/types.go",
                    "package v1\n\ntype Node struct{ Name string }\n",
                ),
                (
                    "kubelet/kubelet.go",
                    "package kubelet\n\nimport \"ex/v1\"\n\ntype Kubelet struct{ node *v1.Node }\n",
                ),
            ],
            &[(
                "kubelet/kubelet.go",
                "package kubelet\n\nimport \"ex/v1\"\n\ntype Kubelet struct{ node *v1.Node }\n// edited\n",
            )],
        ),
        (
            "go-member-call-through-field",
            &[
                ("go.mod", "module ex\n\ngo 1.21\n"),
                (
                    "alloc/types.go",
                    "package alloc\n\ntype Manager interface {\n\tGet() int\n}\n",
                ),
                (
                    "kubelet/kubelet.go",
                    "package kubelet\n\nimport \"ex/alloc\"\n\ntype Kubelet struct {\n\tmgr alloc.Manager\n}\n\nfunc (kl *Kubelet) Run() int {\n\treturn kl.mgr.Get()\n}\n",
                ),
            ],
            &[(
                "kubelet/kubelet.go",
                "package kubelet\n\nimport \"ex/alloc\"\n\ntype Kubelet struct {\n\tmgr alloc.Manager\n}\n\nfunc (kl *Kubelet) Run() int {\n\treturn kl.mgr.Get()\n}\n// edited\n",
            )],
        ),
        (
            "go-stub-rewire-sees-the-definition",
            &[
                ("go.mod", "module ex\n\ngo 1.21\n"),
                (
                    "secret/types.go",
                    "package secret\n\ntype Manager interface{ Get() }\n\ntype secretManager struct{}\n\nfunc (secretManager) Get() {}\n",
                ),
                (
                    "kubelet/kubelet.go",
                    "package kubelet\n\nimport \"ex/secret\"\n\ntype Kubelet struct{ m secret.Manager }\n",
                ),
            ],
            &[(
                "kubelet/kubelet.go",
                "package kubelet\n\nimport \"ex/secret\"\n\ntype Kubelet struct{ m secret.Manager }\n// edited\n",
            )],
        ),
        (
            "go-method-file-salted-declaration",
            &[
                ("go.mod", "module ex\n\ngo 1.21\n"),
                (
                    "x/core/types.go",
                    "package core\n\ntype Event struct{ s int }\n",
                ),
                (
                    "x/core/gen.go",
                    "package core\n\nfunc (e *Event) Reset() {}\n",
                ),
                ("y/core/event.go", "package core\n\ntype Event struct{}\n"),
            ],
            &[(
                "x/core/gen.go",
                "package core\n\nfunc (e *Event) Reset() {}\n// edited\n",
            )],
        ),
        (
            "go-method-file-without-declaring-file",
            &[
                ("go.mod", "module ex\n\ngo 1.21\n"),
                ("v1/clock.go", "package v1\n\ntype Time struct{ s int }\n"),
                ("v1/gen.go", "package v1\n\nfunc (m *Time) Reset() {}\n"),
                (
                    "app/app.go",
                    "package app\n\nimport \"ex/v1\"\n\ntype A struct{ t v1.Time }\n",
                ),
            ],
            &[
                (
                    "v1/gen.go",
                    "package v1\n\nfunc (m *Time) Reset() {}\n// edited\n",
                ),
                (
                    "app/app.go",
                    "package app\n\nimport \"ex/v1\"\n\ntype A struct{ t v1.Time }\n// edited\n",
                ),
            ],
        ),
    ];
    for command in ["extract", "update"] {
        for (case, before, change) in cases {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let some = |files: Files| {
                files
                    .iter()
                    .map(|(r, t)| (*r, Some(*t)))
                    .collect::<Vec<_>>()
            };
            let incremental = base.join("incremental/ex");
            apply(&incremental, &some(before));
            cli(&incremental, command);
            apply(&incremental, &some(change));
            cli(&incremental, command);
            let mut merged: BTreeMap<&str, &str> = before.iter().copied().collect();
            merged.extend(change.iter().copied());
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
            assert_eq!(
                inc_nodes,
                full_nodes,
                "{command} {case}: only incremental {:?}; only full {:?}",
                inc_nodes.difference(&full_nodes).collect::<Vec<_>>(),
                full_nodes.difference(&inc_nodes).collect::<Vec<_>>()
            );
        }
    }
}
