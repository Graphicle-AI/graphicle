// Adapted from Graphify 0.9.131 (fa3d0739, #6101), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_serve_reload_off_loop.py
//! An MCP resource read with no graph, or a corrupt one, answers with a
//! message instead of failing the request; the report resource reads the
//! file beside the server's default graph whether a graph loads or not.
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn read(graph: &Path, uri: &str) -> String {
    let v: Value = graphicle::dispatch(&json!({
        "operation": "serve",
        "action": "resource",
        "path": graph,
        "uri": uri,
    }))
    .unwrap();
    v.as_str()
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string())
}

#[test]
fn read_resource_without_a_graph_answers_with_a_message() {
    let dir = tempfile::tempdir().unwrap();
    let graph = dir.path().join(".graphicle").join("graph.json");
    for uri in [
        "graphicle-graph://stats",
        "graphicle-graph://audit",
        "graphicle-graph://god-nodes",
        "graphicle-graph://surprises",
        "graphicle-graph://questions",
    ] {
        let text = read(&graph, uri);
        assert!(text.contains("No graph loaded"), "{uri}: {text}");
    }
}

#[test]
fn read_resource_handles_a_corrupt_default_graph() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let graph = out.join("graph.json");
    fs::write(&graph, "{not json").unwrap();
    let text = read(&graph, "graphicle-graph://stats");
    assert!(text.contains("No graph loaded"), "{text}");
}

#[test]
fn read_resource_report_reads_beside_the_default_graph() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let graph = out.join("graph.json");
    fs::write(out.join("GRAPH_REPORT.md"), "# Report\nhello\n").unwrap();
    // No graph at all: the report still reads.
    assert!(read(&graph, "graphicle-graph://report").contains("hello"));
}

#[test]
fn read_resource_with_a_graph_works() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let graph = out.join("graph.json");
    fs::write(
        &graph,
        json!({"directed": false, "multigraph": false, "graph": {},
               "nodes": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}],
               "links": [{"source": "a", "target": "b", "relation": "calls"}]})
        .to_string(),
    )
    .unwrap();
    let text = read(&graph, "graphicle-graph://stats");
    assert!(!text.contains("No graph loaded"), "{text}");
}
