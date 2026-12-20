// Adapted from Graphify 0.9.131 (e9c039c0, #6093), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_global_graph.py
//! Removing a repo from the global graph drops its node ids from the
//! surviving hyperedges, and a hyperedge left with no members goes.
use graphicle::graph::Graph;
use serde_json::json;

#[test]
fn prune_repo_cleans_up_dangling_hyperedges() {
    let mut g = Graph::from_node_link(
        &json!({
            "directed": false,
            "multigraph": false,
            "graph": {"hyperedges": [
                {"id": "he1", "nodes": ["repoA::auth", "repoB::api"]},
                {"id": "he2", "nodes": ["repoA::auth", "repoA::user"]}
            ]},
            "nodes": [
                {"id": "repoA::auth", "repo": "repoA", "label": "Auth"},
                {"id": "repoA::user", "repo": "repoA", "label": "User"},
                {"id": "repoB::api", "repo": "repoB", "label": "API"}
            ],
            "links": []
        }),
        "links",
    )
    .unwrap();
    let removed = graphicle::build::prune_repo_from_graph(&mut g, "repoA").unwrap();
    assert_eq!(removed, 2);
    let out = g.to_node_link("links");
    let hyperedges = out["graph"]["hyperedges"].as_array().unwrap();
    assert_eq!(hyperedges.len(), 1);
    assert_eq!(hyperedges[0]["id"], "he1");
    assert_eq!(hyperedges[0]["nodes"], json!(["repoB::api"]));
}
