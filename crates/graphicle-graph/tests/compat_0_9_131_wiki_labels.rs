// Adapted from Graphify 0.9.131 (931f217e, #6149), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_wiki.py
//! A null or non-string node, community or god-node label no longer aborts
//! the wiki export: a null community label is "Community <cid>", a number
//! (0 included) is kept, and a null node label reads "unnamed".
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};
use std::fs;

fn graph(nodes: Value, links: Value) -> Graph {
    Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {}, "nodes": nodes, "links": links}),
        "links",
    )
    .unwrap()
}

#[test]
fn to_wiki_tolerates_none_and_non_string_labels() {
    let g = graph(
        json!([{"id": "n1", "label": null}, {"id": "n2", "label": 123}, {"id": "n3", "label": "render"}]),
        json!([{"source": "n1", "target": "n2", "relation": "calls", "confidence": "EXTRACTED"}]),
    );
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path();
    let labels = json!({"0": null, "1": 7});
    let gods = vec![json!({"id": "n1", "label": null, "degree": 1})];
    let (count, _) = graphicle::to_wiki(
        &g,
        &json!({"0": ["n1", "n2"], "1": ["n3"]}),
        out,
        labels.as_object().unwrap(),
        &Map::new(),
        &gods,
    )
    .unwrap();
    assert_eq!(count, 3);
    assert!(out.join("index.md").exists());
    assert!(out.join("Community_0.md").exists());
    assert!(out.join("7.md").exists());
    let index = fs::read_to_string(out.join("index.md")).unwrap();
    assert!(index.contains("[Community 0](Community_0.md)"), "{index}");
    let community = fs::read_to_string(out.join("Community_0.md")).unwrap();
    assert!(community.starts_with("# Community 0\n"), "{community}");
    assert!(community.contains("- **unnamed**"), "{community}");
    let god = fs::read_to_string(out.join("unnamed.md")).unwrap();
    assert!(god.starts_with("# unnamed\n"), "{god}");
}

fn two_communities() -> Graph {
    graph(
        json!([
            {"id": "parse", "label": "parse", "source_file": "p.py"},
            {"id": "lex", "label": "lex", "source_file": "p.py"},
            {"id": "draw", "label": "draw", "source_file": "d.py"},
        ]),
        json!([
            {"source": "parse", "target": "lex", "relation": "calls", "confidence": "EXTRACTED"},
            {"source": "parse", "target": "draw", "relation": "calls", "confidence": "EXTRACTED"},
        ]),
    )
}

fn export_with(labels: Value) -> String {
    let g = two_communities();
    let dir = tempfile::tempdir().unwrap();
    graphicle::to_wiki(
        &g,
        &json!({"0": ["parse", "lex"], "1": ["draw"]}),
        dir.path(),
        labels.as_object().unwrap(),
        &Map::new(),
        &[json!({"id": "parse", "label": "parse", "degree": 2})],
    )
    .unwrap();
    fs::read_to_string(dir.path().join("parse.md")).unwrap()
}

#[test]
fn god_node_article_links_zero_label_community() {
    let article = export_with(json!({"0": 0, "1": "Rendering Layer"}));
    assert!(article.contains("**Community:** [0](0.md)"), "{article}");
}

#[test]
fn god_node_article_links_null_label_community() {
    let article = export_with(json!({"0": null, "1": "Rendering Layer"}));
    assert!(
        article.contains("**Community:** [Community 0](Community_0.md)"),
        "{article}"
    );
}
