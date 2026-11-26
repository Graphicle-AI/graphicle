// Adapted from Graphify 0.9.118 (31e86d63), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_wiki.py
//! A directed wiki export counts and lists a node's incoming edges too
//! (#5369).
use serde_json::json;

#[test]
fn directed_wiki_articles_include_incoming_edges() {
    let data = json!({"directed": true, "multigraph": false, "graph": {},
    "nodes": [
        {"id": "a", "label": "A"}, {"id": "b", "label": "B"}, {"id": "c", "label": "C"},
    ],
    "links": [
        {"source": "b", "target": "a", "relation": "calls", "confidence": "INFERRED"},
        {"source": "a", "target": "c", "relation": "uses", "confidence": "EXTRACTED"},
    ]});
    let g = graphicle::paths::load_node_link_graph(&data).unwrap();
    let a = g.node_index(&json!("a")).unwrap();
    let mapping = (0..g.nodes().len())
        .map(|i| {
            Some(if i == a {
                "0".to_string()
            } else {
                "1".to_string()
            })
        })
        .collect::<Vec<_>>();
    let labels = json!({"0": "Core", "1": "Edge"})
        .as_object()
        .unwrap()
        .clone();
    let community_slugs = json!({"1": "Edge"}).as_object().unwrap().clone();
    let god_slugs = json!({"b": "B_god"}).as_object().unwrap().clone();
    let context = graphicle::wiki::ArticleContext {
        labels: &labels,
        mapping: &mapping,
        community_slugs: &community_slugs,
        god_slugs: &god_slugs,
    };
    let god = graphicle::wiki::god_node_article(&g, a, context).unwrap();
    assert!(god.contains("### calls"), "{god}");
    assert!(god.contains("### uses"), "{god}");
    // The incoming call is marked and links the god article by node id
    // (Graphify 0.9.119).
    assert!(
        god.contains("[B](B_god.md) `INFERRED` _(incoming)_"),
        "{god}"
    );
    let article = graphicle::wiki::community_article(&g, "0", &[a], "Core", context, None).unwrap();
    assert!(article.contains("[Edge](Edge.md)"), "{article}");
    assert!(article.contains("- INFERRED: 1 (50%)"), "{article}");
    assert!(article.contains("(2 shared connections)"), "{article}");
}

/// Graphify 0.9.118 (#2109): the stem budget follows the filesystem's
/// NAME_MAX, which leaves the usual 200 on a 255-byte filesystem, also for
/// an export folder that does not exist yet.
#[cfg(unix)]
#[test]
fn stem_budget_honours_name_max() {
    let dir = tempfile::tempdir().unwrap();
    for out in [dir.path().to_path_buf(), dir.path().join("not/yet/made")] {
        let budget = graphicle::paths::stem_filename_budget(&out, 6, 200);
        assert!(budget <= 200 && budget >= 16, "{budget}");
    }
    assert_eq!(
        graphicle::paths::stem_filename_budget(dir.path(), 6, 100),
        100
    );
}
