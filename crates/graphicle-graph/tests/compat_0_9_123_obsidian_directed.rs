// Adapted from Graphify 0.9.123 (707becd3), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_obsidian_directed_summaries.py
//! Obsidian summaries of a directed graph count incoming edges: in a
//! node's dominant confidence and in its community reach.
use serde_json::{Value, json};
use std::path::Path;

fn run(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn export(dir: &Path, graph: Value) -> std::path::PathBuf {
    let path = dir.join("graph.json");
    std::fs::write(&path, graph.to_string()).unwrap();
    let vault = dir.join("vault");
    let r = run(&[
        "export",
        "obsidian",
        "--graph",
        path.to_str().unwrap(),
        "--dir",
        vault.to_str().unwrap(),
    ]);
    assert_eq!(r.exit_code, 0, "{}", r.stderr);
    vault
}

fn notes(vault: &Path) -> Vec<String> {
    std::fs::read_dir(vault)
        .unwrap()
        .filter_map(|e| std::fs::read_to_string(e.unwrap().path()).ok())
        .collect()
}

#[test]
fn incoming_connection_counts_toward_community_reach() {
    for multigraph in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let vault = export(
            dir.path(),
            json!({
                "directed": true, "multigraph": multigraph, "graph": {},
                "nodes": [
                    {"id": "caller", "label": "Caller", "community": 0},
                    {"id": "target", "label": "Target", "community": 1}
                ],
                "links": [
                    {"source": "caller", "target": "target", "relation": "calls", "confidence": "INFERRED"}
                ]
            }),
        );
        assert!(
            notes(&vault)
                .iter()
                .any(|n| n.contains("[[Target]] - degree 1, connects to 1 community")),
            "multigraph={multigraph}"
        );
        let target = std::fs::read_to_string(vault.join("Target.md")).unwrap();
        assert!(target.contains("  - graphicle/INFERRED\n"), "{target}");
    }
}

#[test]
fn self_loop_counts_once_for_dominant_confidence() {
    let dir = tempfile::tempdir().unwrap();
    let vault = export(
        dir.path(),
        json!({
            "directed": true, "multigraph": true, "graph": {},
            "nodes": [
                {"id": "caller", "label": "Caller", "community": 0},
                {"id": "target", "label": "Target", "community": 1}
            ],
            "links": [
                {"source": "caller", "target": "target", "relation": "calls", "confidence": "INFERRED"},
                {"source": "caller", "target": "target", "relation": "references", "confidence": "INFERRED"},
                {"source": "target", "target": "target", "relation": "calls", "confidence": "EXTRACTED"}
            ]
        }),
    );
    let target = std::fs::read_to_string(vault.join("Target.md")).unwrap();
    assert!(target.contains("  - graphicle/INFERRED\n"), "{target}");
}
