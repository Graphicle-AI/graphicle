//! Mirrors the tests that Graphify 0.9.134 added to
//! `tests/test_file_label_disambiguation.py` (#6136), `tests/test_cli_export.py`
//! (#6258) and `tests/test_update_lock_contention.py` (#6153).
mod compat133;
use compat133::*;
use graphicle::{
    build::{disambiguate_file_labels_in_nodes, disambiguate_file_node_labels},
    graph::Graph,
    watch::{self, RebuildOptions},
};
use serde_json::{Value, json};
use std::fs;

fn file_nodes(rows: &[(&str, &str, &str)]) -> Vec<Value> {
    rows.iter()
        .map(|(id, label, file)| json!({"id": id, "label": label, "file_type": "code", "source_file": file}))
        .collect()
}

fn label(graph: &Graph, id: &str) -> Value {
    let node = graph.nodes().iter().find(|n| n.id == json!(id)).unwrap();
    node.attributes.get("label").unwrap().clone()
}

fn graph_of(nodes: Vec<Value>) -> Graph {
    Graph::from_node_link(
        &json!({"directed": true, "multigraph": false, "graph": {}, "nodes": nodes, "links": []}),
        "links",
    )
    .unwrap()
}

/// A node carried over from an earlier graph keeps the qualified label it got
/// while a same-named sibling existed; once the sibling is gone a full build
/// labels it with the bare basename, so the pass must too.
#[test]
fn label_goes_back_to_basename_once_the_collision_is_gone() {
    let mut graph = graph_of(file_nodes(&[
        ("x_utils", "x/utils.py", "x/utils.py"),
        ("sym", "x/utils.py", "y/x/utils.py.md"),
    ]));
    disambiguate_file_node_labels(&mut graph);
    assert_eq!(label(&graph, "x_utils"), "utils.py");
    assert_eq!(
        label(&graph, "sym"),
        "x/utils.py",
        "not a file label for its source"
    );
    let mut nodes = file_nodes(&[("x_util", "x/util.ts", "x/util.ts")]);
    disambiguate_file_labels_in_nodes(&mut nodes);
    assert_eq!(nodes[0]["label"], "util.ts");
}

#[test]
fn shrinking_three_way_collision_shortens_the_survivors() {
    let mut graph = graph_of(file_nodes(&[
        ("a", "index.ts", "a/x/index.ts"),
        ("b", "index.ts", "b/x/index.ts"),
        ("c", "index.ts", "c/index.ts"),
    ]));
    disambiguate_file_node_labels(&mut graph);
    assert_eq!(label(&graph, "a"), "a/x/index.ts");
    graph.remove_nodes_from(&[json!("b")]).unwrap();
    disambiguate_file_node_labels(&mut graph);
    assert_eq!(label(&graph, "a"), "x/index.ts");
    assert_eq!(label(&graph, "c"), "c/index.ts");
}

#[test]
fn incremental_run_drops_the_qualifier_when_the_sibling_is_deleted() {
    for command in COMMANDS {
        for (name, body) in [
            ("utils.py", "def FN():\n    return 1\n"),
            ("util.c", "int FN(void) { return 1; }\n"),
            ("util.ts", "export function FN() { return 1; }\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (x, y) = (format!("x/{name}"), format!("y/{name}"));
            apply(
                &root,
                &[
                    (x.as_str(), Some(body.replace("FN", "fn_x").as_str())),
                    (y.as_str(), Some(body.replace("FN", "fn_y").as_str())),
                ],
            );
            let run = || -> Vec<(String, String)> {
                cli(&root, command);
                let graph = graph(&root);
                node(&graph, "fn_x()");
                nodes(&graph)
                    .iter()
                    .map(|n| {
                        (
                            n["source_file"].as_str().unwrap_or(""),
                            n["label"].as_str().unwrap(),
                        )
                    })
                    .filter(|(file, label)| !file.is_empty() && [name, &x, &y].contains(label))
                    .map(|(file, label)| (file.to_string(), label.to_string()))
                    .collect()
            };
            assert!(run().contains(&(x.clone(), x.clone())), "{command} {name}");
            apply(&root, &[(y.as_str(), None)]);
            assert_eq!(run(), [(x.clone(), name.to_string())], "{command} {name}");
        }
    }
}

/// Filtering out an import can leave its stub isolated in a saved graph.
#[test]
fn reclustering_preserves_external_stubs() {
    for command in ["cluster-only", "label"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut all = file_nodes(&[("a", "a.py", "a.py"), ("b", "b.py", "b.py")]);
        for id in ["unused", "member"] {
            all.push(
                json!({"id": id, "label": id, "external": true, "type": "external",
                            "file_type": "concept", "source_file": ""}),
            );
        }
        let links = json!([{"source": "a", "target": "b", "relation": "imports",
            "confidence": "EXTRACTED", "confidence_score": 1.0, "source_file": "a.py"}]);
        let group =
            json!({"id": "group", "nodes": ["a", "b", "member"], "relation": "participate_in"});
        fs::create_dir_all(root.join(".graphicle")).unwrap();
        fs::write(
            root.join(".graphicle/graph.json"),
            json!({"nodes": all, "links": links, "hyperedges": [group]}).to_string(),
        )
        .unwrap();
        let mut args = vec![
            command.to_string(),
            root.display().to_string(),
            "--no-viz".into(),
        ];
        if command == "cluster-only" {
            args.push("--no-label".into());
        }
        let out = graphicle::cli::run(&args);
        assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
        let saved = graph(&root);
        let mut ids: Vec<&str> = nodes(&saved)
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, ["a", "b", "member", "unused"], "{command}");
        assert_eq!(edges(&saved).len(), 1);
        assert_eq!(edges(&saved)[0]["relation"], "imports");
        assert_eq!(saved["hyperedges"][0]["nodes"], json!(["a", "b", "member"]));
        assert!(root.join(".graphicle/GRAPH_REPORT.md").is_file());
    }
}

/// A hook that names its own paths can win the lock after an incremental
/// request lost it. The queued request's change set is the manifest diff,
/// which the winner's paths do not cover, so the drain still derives it.
#[test]
fn a_queued_incremental_request_is_honoured_by_an_explicit_path_winner() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["a", "b", "c"] {
        fs::write(
            root.join(format!("{name}.py")),
            format!("def f{name}():\n    return 1\n"),
        )
        .unwrap();
    }
    let options = |incremental, changed_paths| RebuildOptions {
        incremental,
        changed_paths,
        no_cluster: true,
        ..Default::default()
    };
    assert!(
        watch::rebuild(&root, &options(false, None))
            .unwrap()
            .success
    );
    fs::write(
        root.join("b.py"),
        "def fb():\n    return 14\n\ndef fb_new():\n    return 1\n",
    )
    .unwrap();
    let out = root.join(".graphicle");
    let lock = watch::RebuildLock::acquire(&out, true).unwrap().unwrap();
    assert!(!watch::rebuild(&root, &options(true, None)).unwrap().success);
    assert!(out.join(".pending_incremental").exists());
    drop(lock);
    let a = root.join("a.py");
    fs::write(
        &a,
        "def fa():\n    return 15\n\ndef fa_new():\n    return 1\n",
    )
    .unwrap();
    let done = watch::rebuild(&root, &options(false, Some(vec![a]))).unwrap();
    assert!(done.success, "{:?}", done.messages);
    let graph = graph(&root);
    node(&graph, "fa_new()");
    node(&graph, "fb_new()");
    assert!(!out.join(".pending_incremental").exists());
}
