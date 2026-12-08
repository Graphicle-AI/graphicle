// Adapted from Graphify 0.9.122, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_analyze.py, tests/test_god_nodes_cli.py
//! god_nodes and surprising_connections return nothing for a non-positive
//! top_n, a non-string source_file marks a concept node, and `god-nodes
//! --top -1` is an error (Graphify 0.9.122, cb2c2416).
use graphicle::analyze::{god_nodes, is_concept_node, surprising_connections};
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};

fn attrs(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn graph() -> Graph {
    let mut g = Graph::new(false, false);
    g.add_node(
        json!("hub"),
        attrs(json!({"label": "Auth", "source_file": "auth.py"})),
    )
    .unwrap();
    g.add_node(
        json!("caller"),
        attrs(json!({"label": "login", "source_file": "routes.py"})),
    )
    .unwrap();
    g.add_node(
        json!("non_str"),
        attrs(json!({"label": "weird", "source_file": 123})),
    )
    .unwrap();
    g.add_edge(
        json!("caller"),
        json!("hub"),
        None,
        attrs(json!({"relation": "calls", "confidence": "INFERRED"})),
    )
    .unwrap();
    g.add_edge(
        json!("non_str"),
        json!("hub"),
        None,
        attrs(json!({"relation": "calls", "confidence": "AMBIGUOUS"})),
    )
    .unwrap();
    g
}

#[test]
fn god_nodes_and_surprises_return_empty_when_top_n_non_positive() {
    let g = graph();
    assert!(god_nodes(&g, 0, None).unwrap().is_empty());
    assert!(god_nodes(&g, -1, None).unwrap().is_empty());
    let communities = vec![(0, vec![json!("hub")]), (1, vec![json!("caller")])];
    assert!(
        surprising_connections(&g, &communities, 0)
            .unwrap()
            .is_empty()
    );
    assert!(
        surprising_connections(&g, &communities, -1)
            .unwrap()
            .is_empty()
    );
    assert!(
        surprising_connections(&g, &Vec::new(), 0)
            .unwrap()
            .is_empty()
    );
    let non_str = g.node_index(&json!("non_str")).unwrap();
    assert!(is_concept_node(&g, non_str).unwrap());
}

#[test]
fn god_nodes_cli_top_zero_and_negative() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.json");
    std::fs::write(
        &path,
        serde_json::to_string(&graph().to_node_link("links")).unwrap(),
    )
    .unwrap();
    let run = |top: &str, json_flag: bool| {
        let mut args = vec![
            "god-nodes".to_string(),
            "--graph".into(),
            path.to_string_lossy().into_owned(),
            "--top".into(),
            top.into(),
        ];
        if json_flag {
            args.push("--json".into());
        }
        graphicle::cli::run(&args)
    };
    let zero = run("0", true);
    assert_eq!(zero.exit_code, 0, "{}", zero.stderr);
    assert_eq!(
        serde_json::from_str::<Value>(&zero.stdout).unwrap(),
        json!([])
    );
    let negative = run("-1", false);
    assert_eq!(negative.exit_code, 1);
    assert!(
        negative.stderr.contains("--top must be >= 0"),
        "{}",
        negative.stderr
    );
}
