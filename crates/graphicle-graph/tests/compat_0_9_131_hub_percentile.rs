// Adapted from Graphify 0.9.131 (b38059cf, #6037; b5187d9c, #6102),
// Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cluster.py, tests/test_cluster_exclude_hubs.py,
// tests/test_god_nodes_exclude_hubs.py, tests/test_serve_affected_seeds.py
//! `exclude_hubs_percentile` outside 0 to 100 (or not finite) fails closed
//! with a clear error in god_nodes, cluster and the MCP god_nodes tool; a
//! valid one still works.
use graphicle::graph::Graph;
use serde_json::{Value, json};

fn graph() -> Graph {
    let mut nodes = vec![json!({"id": "hub", "label": "hub()", "source_file": "a.py"})];
    let mut links = vec![];
    for i in 0..6 {
        nodes.push(
            json!({"id": format!("leaf{i}"), "label": format!("leaf{i}()"), "source_file": "a.py"}),
        );
        links.push(json!({"source": "hub", "target": format!("leaf{i}"), "relation": "calls"}));
    }
    links.push(json!({"source": "leaf0", "target": "leaf1", "relation": "calls"}));
    Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {}, "nodes": nodes, "links": links}),
        "links",
    )
    .unwrap()
}

const BAD: [f64; 5] = [-1.0, 101.0, 150.0, f64::NAN, f64::INFINITY];

#[test]
fn god_nodes_out_of_range_percentile_is_an_error() {
    let g = graph();
    for bad in BAD {
        let error = graphicle::analyze::god_nodes(&g, 10, Some(bad))
            .unwrap_err()
            .to_string();
        assert!(error.contains("exclude_hubs_percentile"), "{bad}: {error}");
    }
    assert!(graphicle::analyze::god_nodes(&g, 10, Some(90.0)).is_ok());
}

#[test]
fn cluster_out_of_range_percentile_is_an_error() {
    let g = graph();
    for bad in BAD.into_iter().chain([105.0, -5.0]) {
        let error = graphicle::cluster::cluster(&g, 1.0, Some(bad), "auto")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("between 0 and 100") || error.contains("exclude_hubs_percentile"),
            "{bad}: {error}"
        );
    }
    let communities = graphicle::cluster::cluster(&g, 1.0, Some(50.0), "auto").unwrap();
    let placed: usize = communities.iter().map(|(_, members)| members.len()).sum();
    assert_eq!(placed, g.nodes().len());
}

#[test]
fn mcp_god_nodes_rejects_an_out_of_range_percentile() {
    let ctx = graphicle::serve::GraphContext::new(graph()).unwrap();
    let call =
        |args: Value| graphicle::serve::call_graph_tool(&ctx, "god_nodes", &args, None).unwrap();
    for bad in [150, -1] {
        let text = call(json!({"exclude_hubs_percentile": bad}));
        assert!(
            text.contains("error: exclude_hubs_percentile must be between 0 and 100"),
            "{bad}: {text}"
        );
    }
}
