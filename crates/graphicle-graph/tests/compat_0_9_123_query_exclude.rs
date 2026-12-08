// Adapted from Graphify 0.9.123 (fd287899), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_query_cli.py
//! `query --no-tests` and `--exclude REGEX` drop nodes by source path
//! before traversal.
use serde_json::json;

fn run(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

#[test]
fn query_path_exclusions_apply_before_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.json");
    let files = [
        ("entry", "src/entry.py"),
        ("fixture", "pkg\\tests\\fixture.py"),
        ("behind", "src/behind.py"),
        ("tool", "tools/tool.py"),
        ("doc", "docs/doc.md"),
    ];
    std::fs::write(
        &path,
        json!({
            "directed": false, "multigraph": false, "graph": {},
            "nodes": files.iter().map(|(l, p)| json!({"id": l, "label": l, "source_file": p})).collect::<Vec<_>>(),
            "links": [
                {"source": "entry", "target": "fixture", "relation": "calls"},
                {"source": "fixture", "target": "behind", "relation": "calls"},
                {"source": "entry", "target": "tool", "relation": "calls"},
                {"source": "entry", "target": "doc", "relation": "calls"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let graph = path.to_str().unwrap();
    for mode in [None, Some("--dfs")] {
        let mut argv = vec![
            "query",
            "entry",
            "--graph",
            graph,
            "--no-tests",
            "--exclude",
            "^tools/",
            "--exclude=^docs/",
        ];
        argv.extend(mode);
        let r = run(&argv);
        assert!(r.stdout.contains("NODE entry"), "{}", r.stdout);
        for excluded in ["fixture", "behind", "tool", "doc"] {
            assert!(
                !r.stdout.contains(&format!("NODE {excluded}")),
                "{}",
                r.stdout
            );
        }
        argv.extend(["--seed", "fixture"]);
        let r = run(&argv);
        assert_ne!(r.exit_code, 0);
        assert!(r.stdout.contains("No unique node match"), "{}", r.stdout);
    }
}

#[test]
fn query_rejects_missing_or_invalid_path_regex() {
    // Adapted: the options are checked once the graph is open, so a graph
    // is given.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.json");
    std::fs::write(
        &path,
        json!({"directed": false, "multigraph": false, "graph": {},
               "nodes": [{"id": "entry", "label": "entry", "source_file": "src/entry.py"}],
               "links": []})
        .to_string(),
    )
    .unwrap();
    let graph = path.to_str().unwrap();
    for option in [
        vec!["--exclude"],
        vec!["--exclude="],
        vec!["--exclude", "["],
    ] {
        let mut argv = vec!["query", "entry", "--graph", graph];
        argv.extend(option.iter().copied());
        let r = run(&argv);
        assert_ne!(r.exit_code, 0, "{option:?}");
        assert!(r.stderr.contains("--exclude"), "{option:?}: {}", r.stderr);
    }
}
