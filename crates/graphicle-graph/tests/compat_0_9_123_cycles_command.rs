// Adapted from Graphify 0.9.123 (867fff72, b1233c92), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_cycles_cli.py, tests/test_serve.py
//! `graphicle cycles` and the `import_cycles` MCP tool.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn run(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

fn cycle_graph(dir: &Path) -> PathBuf {
    let node = |id: &str| json!({"id": id, "label": format!("{id}.py"), "file_type": "code", "source_file": format!("{id}.py")});
    let edge = |a: &str, b: &str| json!({"source": a, "target": b, "relation": "imports_from", "source_file": format!("{a}.py"), "confidence": "EXTRACTED"});
    let gp = dir.join("graph.json");
    std::fs::write(
        &gp,
        json!({
            "directed": true, "multigraph": false, "graph": {},
            "nodes": [node("a"), node("b"), node("c"), node("d")],
            "links": [edge("a", "b"), edge("b", "a"), edge("b", "c"), edge("c", "d"), edge("d", "b")]
        })
        .to_string(),
    )
    .unwrap();
    gp
}

#[test]
fn cycles_cli_text_and_json_output() {
    let dir = tempfile::tempdir().unwrap();
    let gp = cycle_graph(dir.path());
    let g = gp.to_str().unwrap();
    let r = run(&["cycles", "--graph", g]);
    assert_eq!(r.exit_code, 0, "{}", r.stderr);
    assert!(
        r.stdout.contains("Import cycles (2 found):"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("a.py -> b.py -> a.py (length 2)"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("b.py -> c.py -> d.py -> b.py (length 3)"),
        "{}",
        r.stdout
    );
    let r = run(&["import_cycles", "--graph", g, "--json", "--max-length", "2"]);
    assert_eq!(r.exit_code, 0, "{}", r.stderr);
    let parsed: Value = serde_json::from_str(&r.stdout).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 1);
    assert_eq!(parsed[0]["length"], 2);
    let r = run(&["cycles", "--graph", g, "--top", "0"]);
    assert!(
        r.stdout
            .contains("No circular import dependencies detected."),
        "{}",
        r.stdout
    );
}

#[test]
fn cycles_cli_rejects_bad_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let gp = cycle_graph(dir.path());
    let g = gp.to_str().unwrap();
    for (flag, value) in [("--max-length", "0"), ("--top", "-1"), ("--top", "x")] {
        let r = run(&["cycles", "--graph", g, flag, value]);
        assert_ne!(r.exit_code, 0, "{flag} {value}");
        assert!(r.stderr.contains(flag), "{flag}: {}", r.stderr);
    }
    let r = run(&[
        "import-cycles",
        "--graph",
        dir.path().join("missing.json").to_str().unwrap(),
    ]);
    assert_ne!(r.exit_code, 0);
    assert!(r.stderr.contains("graph file not found"), "{}", r.stderr);
}

#[test]
fn import_cycles_tool_text_and_argument_checks() {
    let dir = tempfile::tempdir().unwrap();
    let gp = cycle_graph(dir.path());
    let ctx =
        graphicle::serve::GraphContext::new(graphicle::serve::load_graph(&gp).unwrap()).unwrap();
    let call = |args: Value| {
        graphicle::serve::call_graph_tool(&ctx, "import_cycles", &args, Some(&gp)).unwrap()
    };
    let text = call(json!({}));
    assert!(text.contains("Import cycles (2 found):"), "{text}");
    let text = call(json!({"max_cycle_length": null, "top_n": null}));
    assert!(text.contains("Import cycles (2 found):"), "{text}");
    assert_eq!(
        call(json!({"max_cycle_length": true})),
        "error: max_cycle_length must be an integer"
    );
    assert_eq!(
        call(json!({"top_n": "x"})),
        "error: top_n must be an integer"
    );
    // Bounds below the minimum are raised to it.
    let text = call(json!({"max_cycle_length": 0}));
    assert!(
        text.contains("No circular import dependencies detected."),
        "{text}"
    );
    assert!(call(json!({"top_n": -3})).contains("No circular import dependencies detected."));
}
