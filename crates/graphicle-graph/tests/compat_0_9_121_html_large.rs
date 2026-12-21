// Adapted from Graphify 0.9.121 (03340395, f6d6924d) and 0.9.124
// (ccb36413), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_html_large.py
//! The Canvas renderer for large graphs. Small graphs keep the vis-network
//! page; a graph above the comfort threshold with an explicit node limit
//! gets the compact binary payload and Canvas page, never a browser-side
//! force simulation. Upstream's script checks run the page's text; here the
//! same text is checked.
use base64::Engine as _;
use graphicle::build::Diagnostics;
use graphicle::cluster::Communities;
use graphicle::exporters::html::{HtmlOptions, to_html};
use graphicle::exporters::html_large::{large_layout, to_large_html};
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn large_graph(n: usize) -> (Graph, Communities, BTreeMap<i64, Value>) {
    let nodes = (0..n)
        .map(|i| {
            json!({"id": format!("n{i}"), "label": format!("Node {i}"),
                   "source_file": format!("src/file{}.py", i % 50), "file_type": "code"})
        })
        .collect::<Vec<_>>();
    let links = (0..n)
        .map(|i| {
            json!({"source": format!("n{i}"), "target": format!("n{}", (i * 7 + 1) % n),
                   "relation": "calls",
                   "confidence": if i % 2 == 1 { "EXTRACTED" } else { "INFERRED" }})
        })
        .collect::<Vec<_>>();
    let g = Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {},
                "nodes": nodes, "links": links}),
        "links",
    )
    .unwrap();
    let communities: Communities = (0..n.div_ceil(100))
        .map(|c| {
            (
                c as i64,
                (c * 100..n.min((c + 1) * 100))
                    .map(|j| json!(format!("n{j}")))
                    .collect(),
            )
        })
        .collect();
    let labels = communities
        .iter()
        .map(|(c, _)| (*c, json!(format!("Community {c}"))))
        .collect();
    (g, communities, labels)
}

fn options(labels: BTreeMap<i64, Value>, node_limit: Option<i64>) -> HtmlOptions {
    HtmlOptions {
        community_labels: labels,
        node_limit,
        ..Default::default()
    }
}

fn between<'a>(html: &'a str, open: &str) -> &'a str {
    let start = html.find(open).unwrap_or_else(|| panic!("{open} missing")) + open.len();
    let end = html[start..].find("</script>").unwrap() + start;
    &html[start..end]
}

fn meta_and_payload(html: &str) -> (Value, Vec<u8>) {
    let meta = between(
        html,
        r#"<script id="graphicle-meta" type="application/json">"#,
    );
    let payload = between(
        html,
        r#"<script id="graphicle-payload" type="application/octet-stream">"#,
    );
    (
        serde_json::from_str(meta).unwrap(),
        base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .unwrap(),
    )
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn canvas_html(dir: &Path, n: usize) -> String {
    let (g, communities, labels) = large_graph(n);
    let out = dir.join("graph.html");
    let mut d = Diagnostics::default();
    assert!(
        to_html(
            &g,
            &communities,
            &out,
            &options(labels, Some(n as i64)),
            &mut d
        )
        .unwrap()
    );
    fs::read_to_string(out).unwrap()
}

/// The source of one top-level function of the Canvas script.
fn js_function<'a>(html: &'a str, name: &str) -> &'a str {
    let start = html.find(&format!("function {name}(")).unwrap();
    let end = html[start + 1..].find("\n  function ").unwrap() + start + 1;
    &html[start..end]
}

#[test]
fn large_graph_uses_canvas_binary_renderer() {
    let dir = tempfile::tempdir().unwrap();
    let (g, communities, _) = large_graph(6001);
    let html = canvas_html(dir.path(), 6001);
    assert!(html.contains(r#"data-graphicle-renderer="canvas-large""#));
    // Graphify 0.9.124 (ccb36413): the Canvas sidebar keeps its order too.
    assert!(html.contains("enableLegendReordering(legendEl)"));
    // Graphify 0.9.132 (#6073): rows can be grouped by their first word.
    assert!(html.contains("enableLegendGrouping(legendEl, toggleAllCommunities)"));
    assert!(html.contains("function enableLegendGrouping(legend, setVisibility)"));
    assert!(html.contains("function enableLegendReordering(legend)"));
    assert!(html.contains("row.dataset.community = item.communityId;"));
    assert!(!html.contains("new vis.Network"));
    assert!(html.contains(r#"id="graphicle-payload""#));
    assert!(html.contains("6,001 nodes &middot;"));

    let (meta, payload) = meta_and_payload(&html);
    assert_eq!(meta["node_count"], json!(g.node_count()));
    assert_eq!(meta["edge_count"], json!(g.edge_count()));
    assert_eq!(meta["community_count"], json!(communities.len()));
    assert_eq!(&payload[..4], b"GFY1");
    assert_eq!(u32_at(&payload, 4) as usize, g.node_count());
    assert_eq!(u32_at(&payload, 8) as usize, g.edge_count());
    assert_eq!(meta["sections"].as_object().unwrap().len(), 12);
    // Each legend row names its original community id for the saved order.
    let legend = meta["legend"].as_array().unwrap();
    assert!(
        legend
            .iter()
            .all(|row| row["communityId"].is_string() && row["cid"].is_u64())
    );
}

/// The Canvas page reads the learning sidecar beside graph.html, or every
/// learning byte would stay 0 and the rings disappear on large graphs.
#[test]
fn large_graph_loads_learning_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("out");
    fs::create_dir(&out_dir).unwrap();
    fs::write(
        out_dir.join(graphicle::reflect::LEARNING_SIDECAR_NAME),
        json!({"version": 1, "nodes": {
            "n0": {"status": "preferred", "uses": 2, "score": 3, "source_file": ""},
            "n1": {"status": "contested", "uses": 1, "neg": 1, "source_file": ""}
        }})
        .to_string(),
    )
    .unwrap();
    let (g, communities, labels) = large_graph(6001);
    let out = out_dir.join("graph.html");
    let mut d = Diagnostics::default();
    assert!(to_html(&g, &communities, &out, &options(labels, Some(6001)), &mut d).unwrap());
    let (meta, payload) = meta_and_payload(&fs::read_to_string(out).unwrap());
    let offset = meta["sections"]["learning"].as_u64().unwrap() as usize;
    let codes = &payload[offset..offset + meta["node_count"].as_u64().unwrap() as usize];
    assert_eq!(codes[0], 1, "preferred -> green ring");
    assert_eq!(codes[1], 2, "contested -> amber ring");
    assert_eq!(codes[2], 0, "unannotated");
}

#[test]
fn hidden_communities_hide_their_edges() {
    let dir = tempfile::tempdir().unwrap();
    let html = canvas_html(dir.path(), 6001);
    let draw_edges = js_function(&html, "drawEdges");
    assert!(draw_edges.contains("hiddenCommunities.has(community[a])"));
    assert!(draw_edges.contains("hiddenCommunities.has(community[b])"));
}

#[test]
fn large_graph_exposes_edge_relations() {
    let dir = tempfile::tempdir().unwrap();
    let html = canvas_html(dir.path(), 6001);
    let (meta, _) = meta_and_payload(&html);
    assert!(
        meta["relations"]
            .as_array()
            .unwrap()
            .contains(&json!("calls"))
    );
    assert!(js_function(&html, "showInfo").contains("relations[edgeRelation[e]]"));
    // The inspected node's edge relations are also drawn on the map.
    assert!(js_function(&html, "drawFocusedEdgeLabels").contains("relations[edgeRelation[e]]"));
    assert!(js_function(&html, "drawOverlay").contains("drawFocusedEdgeLabels("));
}

/// A call without a node limit keeps the strict contract: a graph above the
/// effective limit is refused rather than aggregated or drawn on Canvas
/// (the command line always passes its limit).
#[test]
fn to_html_without_node_limit_raises_above_default() {
    if std::env::var_os("GRAPHICLE_VIZ_NODE_LIMIT").is_some() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (g, communities, _) = large_graph(5001);
    let mut d = Diagnostics::default();
    let err = to_html(
        &g,
        &communities,
        &dir.path().join("graph.html"),
        &HtmlOptions::default(),
        &mut d,
    )
    .unwrap_err();
    assert!(err.to_string().contains("too large for HTML viz"), "{err}");
    assert!(!dir.path().join("graph.html").exists());
}

#[test]
fn large_graph_payload_escapes_html_breakout() {
    let dir = tempfile::tempdir().unwrap();
    let evil = "x</script><script>alert(1)</script>";
    let g = Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {},
            "nodes": [{"id": "a", "label": evil, "source_file": "a.py", "file_type": "code"},
                      {"id": "b", "label": "normal", "source_file": "b.py", "file_type": "code"}],
            "links": [{"source": "a", "target": "b", "relation": "imports",
                       "confidence": "EXTRACTED"}]}),
        "links",
    )
    .unwrap();
    let communities: Communities = vec![(0, vec![json!("a")]), (1, vec![json!("b")])];
    let labels = BTreeMap::from([(0, json!("Community </script>")), (1, json!("Normal"))]);
    let out = dir.path().join("graph.html");
    assert!(
        to_large_html(
            &g,
            &communities,
            &out,
            &options(labels, None),
            &json!({}),
            Some("test"),
        )
        .unwrap()
    );
    let html = fs::read_to_string(&out).unwrap();
    assert!(!html.contains("</script><script>alert(1)</script>"));
    assert!(!html.contains("Community </script>"));
    // The community label goes through the JSON escaping path.
    assert!(html.contains("\\u003c"));
    let (meta, payload) = meta_and_payload(&html);
    assert_eq!(meta["node_count"], json!(2));
    assert_eq!(&payload[..4], b"GFY1");
    assert!(html.contains("<title>Graphicle - test</title>"));
}

/// The Canvas page is self-contained: no script, style or font is fetched
/// (the vis-network page's one script is not loaded either).
#[test]
fn large_graph_page_loads_nothing_from_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let html = canvas_html(dir.path(), 6001);
    for needle in ["http://", "https://", " src=", "@import", "url(", "fetch("] {
        assert!(!html.contains(needle), "{needle}");
    }
}

#[test]
fn small_graph_keeps_vis_network() {
    let dir = tempfile::tempdir().unwrap();
    let g = Graph::from_node_link(
        &json!({"directed": false, "multigraph": false, "graph": {},
            "nodes": [{"id": "a", "label": "a", "file_type": "code", "source_file": "a.py"},
                      {"id": "b", "label": "b", "file_type": "code", "source_file": "b.py"}],
            "links": [{"source": "a", "target": "b", "relation": "imports"}]}),
        "links",
    )
    .unwrap();
    let out = dir.path().join("graph.html");
    let mut d = Diagnostics::default();
    to_html(
        &g,
        &vec![(0, vec![json!("a"), json!("b")])],
        &out,
        &HtmlOptions::default(),
        &mut d,
    )
    .unwrap();
    let html = fs::read_to_string(out).unwrap();
    assert!(html.contains("vis-network"));
    assert!(html.contains("new vis.Network"));
    assert!(!html.contains(r#"data-graphicle-renderer="canvas-large""#));
}

#[test]
fn graph_above_limit_still_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let (g, communities, labels) = large_graph(6001);
    let out = dir.path().join("graph.html");
    let mut d = Diagnostics::default();
    to_html(&g, &communities, &out, &options(labels, Some(100)), &mut d).unwrap();
    assert!(
        d.stdout
            .iter()
            .any(|line| line.contains("Building aggregated community view")),
        "{:?}",
        d.stdout
    );
    let html = fs::read_to_string(out).unwrap();
    assert!(html.contains("vis-network"));
    assert!(!html.contains(r#"data-graphicle-renderer="canvas-large""#));
}

#[test]
fn large_layout_is_deterministic_and_finite() {
    let (g, _, _) = large_graph(501);
    let node_community = (0..501).map(|i| i64::from(i >= 251)).collect::<Vec<_>>();
    let first = large_layout(&g, &node_community);
    let second = large_layout(&g, &node_community);
    assert_eq!(first, second);
    assert_eq!(first.len(), g.node_count());
    for (x, y) in first {
        assert!(x.is_finite() && y.is_finite());
    }
}
