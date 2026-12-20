// Adapted from Graphify 0.9.131 (3805a5b2 #6048, 83e8cf7d #6049, 102d4293
// #6050, 5077c13a #6042, 045dee88 #6038, 089496c4 #6041), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_affected_cli.py, tests/test_god_nodes_cli.py,
// tests/test_cycles_cli.py, tests/test_serve_affected_seeds.py,
// tests/test_serve.py
//! `affected`, `god-nodes` and `cycles` refuse a missing or empty flag value
//! and a non-positive `affected --depth`; the MCP tools refuse a boolean
//! depth, an invalid pull-request number (before gh runs) and a missing or
//! non-string question with a structured error.
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn write_graph(dir: &Path) -> PathBuf {
    let gp = dir.join("graph.json");
    fs::write(
        &gp,
        json!({
            "directed": true, "multigraph": false, "graph": {},
            "nodes": [
                {"id": "a", "label": "a.py", "source_file": "a.py", "file_type": "code"},
                {"id": "b", "label": "b.py", "source_file": "b.py", "file_type": "code"},
                {"id": "transition_state", "label": "transition_state()", "source_file": "a.py", "file_type": "code"},
            ],
            "links": [
                {"source": "a", "target": "b", "relation": "imports_from"},
                {"source": "b", "target": "a", "relation": "imports_from"},
                {"source": "transition_state", "target": "b", "relation": "calls"},
            ],
        })
        .to_string(),
    )
    .unwrap();
    gp
}

fn run(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn assert_refused(args: &[&str], expected: &str) {
    let r = run(args);
    assert_eq!(r.exit_code, 1, "{args:?}: {} {}", r.stdout, r.stderr);
    assert!(r.stderr.contains(expected), "{args:?}: {}", r.stderr);
}

#[test]
fn affected_cli_rejects_missing_flag_values_and_non_positive_depth() {
    let dir = tempfile::tempdir().unwrap();
    let gp = write_graph(dir.path());
    let gp = gp.to_str().unwrap();
    for (extra, expected) in [
        (vec!["--depth", "0"], "--depth must be >= 1"),
        (vec!["--depth=-1"], "--depth must be >= 1"),
        (vec!["--depth"], "--depth requires a value"),
        (vec!["--relation"], "--relation requires a value"),
        (vec!["--relation="], "--relation requires a value"),
        (vec!["--graph"], "--graph requires a path"),
        (vec!["--graph="], "--graph requires a path"),
    ] {
        let mut args = vec!["affected", "transition_state"];
        if !extra.iter().any(|a| a.starts_with("--graph")) {
            args.extend(["--graph", gp]);
        }
        args.extend(extra.iter().copied());
        assert_refused(&args, expected);
    }
}

#[test]
fn god_nodes_cli_rejects_missing_flag_values() {
    let dir = tempfile::tempdir().unwrap();
    let gp = write_graph(dir.path());
    let gp = gp.to_str().unwrap();
    for (extra, expected) in [
        (vec!["--graph"], "--graph requires a path"),
        (vec!["--graph", ""], "--graph requires a path"),
        (vec!["--graph="], "--graph requires a path"),
        (vec!["--top"], "--top requires a value"),
        (vec!["--exclude-hubs"], "--exclude-hubs requires a value"),
    ] {
        let mut args = vec!["god-nodes"];
        if !extra[0].starts_with("--graph") {
            args.extend(["--graph", gp]);
        }
        args.extend(extra.iter().copied());
        assert_refused(&args, expected);
    }
}

#[test]
fn cycles_cli_rejects_missing_flag_values() {
    let dir = tempfile::tempdir().unwrap();
    let gp = write_graph(dir.path());
    let gp = gp.to_str().unwrap();
    for (extra, expected) in [
        (vec!["--graph"], "--graph requires a path"),
        (vec!["--graph", ""], "--graph requires a path"),
        (vec!["--graph="], "--graph requires a path"),
        (vec!["--max-length"], "--max-length requires a value"),
        (vec!["--top"], "--top requires a value"),
    ] {
        let mut args = vec!["cycles"];
        if !extra[0].starts_with("--graph") {
            args.extend(["--graph", gp]);
        }
        args.extend(extra.iter().copied());
        assert_refused(&args, expected);
    }
}

fn context() -> graphicle::serve::GraphContext {
    graphicle::serve::GraphContext::new(
        Graph::from_node_link(
            &json!({
                "directed": true, "multigraph": false, "graph": {},
                "nodes": [
                    {"id": "helper", "label": "helper()", "source_file": "a.py", "community": 0},
                    {"id": "main", "label": "main()", "source_file": "a.py", "community": 0},
                ],
                "links": [{"source": "main", "target": "helper", "relation": "calls"}],
            }),
            "links",
        )
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn mcp_tools_reject_malformed_arguments() {
    let ctx = context();
    let call = |name: &str, args: Value| {
        graphicle::serve::call_graph_tool(&ctx, name, &args, None).unwrap()
    };
    for args in [
        json!({}),
        json!({"question": null}),
        json!({"question": 123}),
        json!({"question": ["a"]}),
    ] {
        assert!(
            call("query_graph", args.clone()).contains("error: question must be a string"),
            "{args}"
        );
    }
    for args in [
        json!({}),
        json!({"pr_number": "abc"}),
        json!({"pr_number": 0}),
        json!({"pr_number": -1}),
        json!({"pr_number": true}),
    ] {
        assert!(
            call("get_pr_impact", args.clone())
                .contains("error: pr_number must be a positive integer"),
            "{args}"
        );
    }
    for bad in [json!(true), json!(false), json!("bad")] {
        assert!(
            call("affected", json!({"target": "helper()", "depth": bad}))
                .contains("error: depth must be an integer"),
            "{bad}"
        );
    }
}
