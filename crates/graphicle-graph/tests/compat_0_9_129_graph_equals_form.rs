// Adapted from Graphify 0.9.129 (8c5827d9, #5940), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_graph_equals_form_cli.py
//! `--graph=PATH` and `--graph PATH` select the graph in `section`,
//! `diagnose`, `tree`, `export` and `cluster-only`. Graphicle's command
//! line reads every `--name=value` the same way, so these check that the
//! selected graph, not the default one, is what each command reads.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn run(args: &[String]) -> graphicle::cli::Output {
    graphicle::cli::run(args)
}

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn write_graph(top: &Path) -> PathBuf {
    let dir = top.join("somewhere");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("notes.md"), "# Notes\n\nSelectedGraphBody\n").unwrap();
    let graph = json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": [
            {"id": "alpha", "label": "AlphaFn", "source_file": "alpha.py", "source_location": "L1"},
            {"id": "beta", "label": "BetaFn", "source_file": "beta.py", "source_location": "L2"},
            {"id": "notes", "label": "Notes", "source_file": "notes.md", "node_kind": "page"},
        ],
        "links": [
            {"source": "alpha", "target": "beta", "relation": "calls", "context": "call", "confidence": "EXTRACTED"}
        ],
    });
    let path = dir.join("graph.json");
    fs::write(&path, graph.to_string()).unwrap();
    path
}

fn graph_arg(form: &str, path: &Path) -> Vec<String> {
    let p = path.to_str().unwrap().to_string();
    if form == "equals" {
        vec![format!("--graph={p}")]
    } else {
        vec!["--graph".into(), p]
    }
}

const FORMS: [&str; 2] = ["equals", "space"];

fn top() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    (dir, top)
}

#[test]
fn section_reads_the_selected_graph() {
    for form in FORMS {
        let (_d, top) = top();
        let gp = write_graph(&top);
        let mut args = argv(&["section", "Notes"]);
        args.extend(graph_arg(form, &gp));
        let r = run(&args);
        assert_eq!(r.exit_code, 0, "{form}: {}", r.stderr);
        assert!(
            r.stdout.contains("SelectedGraphBody"),
            "{form}: {}",
            r.stdout
        );
    }
}

#[test]
fn diagnose_reads_the_selected_graph() {
    for form in FORMS {
        let (_d, top) = top();
        let gp = write_graph(&top);
        let mut args = argv(&["diagnose", "multigraph", "--json"]);
        args.extend(graph_arg(form, &gp));
        let r = run(&args);
        assert_eq!(r.exit_code, 0, "{form}: {}", r.stderr);
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        assert!(v.as_object().is_some_and(|o| !o.is_empty()), "{form}: {v}");
    }
}

#[test]
fn tree_renders_the_selected_graph() {
    for form in FORMS {
        let (_d, top) = top();
        let gp = write_graph(&top);
        let out = top.join("tree.html");
        let mut args = argv(&["tree", "--output", out.to_str().unwrap()]);
        args.extend(graph_arg(form, &gp));
        let r = run(&args);
        assert_eq!(r.exit_code, 0, "{form}: {}", r.stderr);
        assert!(
            fs::read_to_string(&out).unwrap().contains("AlphaFn"),
            "{form}"
        );
    }
}

#[test]
fn export_exports_the_selected_graph() {
    for form in FORMS {
        let (_d, top) = top();
        let gp = write_graph(&top);
        let mut args = argv(&["export", "graphml"]);
        args.extend(graph_arg(form, &gp));
        let r = run(&args);
        assert_eq!(r.exit_code, 0, "{form}: {}", r.stderr);
        let text = fs::read_to_string(gp.parent().unwrap().join("graph.graphml")).unwrap();
        assert!(text.contains("AlphaFn"), "{form}");
    }
}

#[test]
fn cluster_only_reads_the_selected_graph() {
    for form in FORMS {
        let (_d, top) = top();
        let gp = write_graph(&top);
        let mut args = argv(&[
            "cluster-only",
            top.to_str().unwrap(),
            "--no-viz",
            "--no-label",
        ]);
        args.extend(graph_arg(form, &gp));
        let r = run(&args);
        assert_eq!(r.exit_code, 0, "{form}: {}", r.stderr);
        let written = top
            .join(graphicle::paths::OUT_DIR.as_str())
            .join("graph.json");
        let v: Value = serde_json::from_str(&fs::read_to_string(written).unwrap()).unwrap();
        let labels: Vec<&str> = v["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["label"].as_str())
            .collect();
        assert!(
            labels.contains(&"AlphaFn") && labels.contains(&"BetaFn"),
            "{form}: {labels:?}"
        );
    }
}
