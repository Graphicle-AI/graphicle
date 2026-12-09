//! The Canvas page for large graphs: what Graphicle holds beyond upstream.
//! A node shown by its id has that id sanitized as a label is; an edge
//! whose direction marker names one end keeps both ends; the script draws
//! every hyperedge the export carries (two-member ones as a band) and reads
//! the little-endian payload on any host.
use base64::Engine as _;
use graphicle::build::Diagnostics;
use graphicle::cluster::Communities;
use graphicle::exporters::html::{HtmlOptions, to_html};
use graphicle::graph::Graph;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const N: usize = 5_100;

/// A graph above the Canvas threshold: a chain of plain nodes, a node with
/// an empty label and control characters in its id, and one edge `a - b`
/// whose `_src` marker names `b` with no `_tgt`.
fn page(dir: &std::path::Path, hyperedges: Value) -> String {
    let mut nodes = (0..N)
        .map(|i| json!({"id": format!("n{i}"), "label": format!("Node {i}")}))
        .collect::<Vec<_>>();
    nodes.push(json!({"id": "bad\u{1}\u{7}id", "label": ""}));
    nodes.push(json!({"id": "a", "label": "A"}));
    nodes.push(json!({"id": "b", "label": "B"}));
    let mut links = (1..N)
        .map(|i| json!({"source": format!("n{}", i - 1), "target": format!("n{i}"), "relation": "calls"}))
        .collect::<Vec<_>>();
    links.push(json!({"source": "a", "target": "b", "relation": "calls", "_src": "b"}));
    let g = Graph::from_node_link(
        &json!({"directed": false, "multigraph": false,
                "graph": {"hyperedges": hyperedges}, "nodes": nodes, "links": links}),
        "links",
    )
    .unwrap();
    let communities: Communities = vec![(
        0,
        g.nodes().iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
    )];
    let out = dir.join("graph.html");
    let options = HtmlOptions {
        community_labels: BTreeMap::from([(0, json!("All"))]),
        node_limit: Some((N + 3) as i64),
        ..Default::default()
    };
    assert!(
        to_html(
            &g,
            &communities,
            &out,
            &options,
            &mut Diagnostics::default()
        )
        .unwrap()
    );
    std::fs::read_to_string(out).unwrap()
}

fn between<'a>(html: &'a str, open: &str) -> &'a str {
    let start = html.find(open).unwrap() + open.len();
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

fn u32s(payload: &[u8], meta: &Value, section: &str, count: usize) -> Vec<u32> {
    let at = meta["sections"][section].as_u64().unwrap() as usize;
    (0..count)
        .map(|k| u32::from_le_bytes(payload[at + 4 * k..at + 4 * k + 4].try_into().unwrap()))
        .collect()
}

#[test]
fn a_node_shown_by_its_id_has_it_sanitized() {
    let dir = tempfile::tempdir().unwrap();
    let (meta, payload) = meta_and_payload(&page(dir.path(), json!([])));
    let at = meta["sections"]["label_blob"].as_u64().unwrap() as usize;
    let len = meta["label_blob_len"].as_u64().unwrap() as usize;
    let blob = &payload[at..at + len];
    assert!(!blob.contains(&1) && !blob.contains(&7));
    assert!(blob.windows(5).any(|w| w == b"badid"));
}

#[test]
fn an_edge_with_one_direction_marker_keeps_both_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (meta, payload) = meta_and_payload(&page(dir.path(), json!([])));
    let m = meta["edge_count"].as_u64().unwrap() as usize;
    let src = u32s(&payload, &meta, "edge_src", m);
    let tgt = u32s(&payload, &meta, "edge_tgt", m);
    assert!(
        src.iter().zip(&tgt).all(|(s, t)| s != t),
        "an edge became a loop"
    );
    // a and b are the last two nodes: the edge runs b -> a, as `_src` says.
    let (a, b) = ((N + 1) as u32, (N + 2) as u32);
    assert!(src.iter().zip(&tgt).any(|(s, t)| (*s, *t) == (b, a)));
}

#[test]
fn every_exported_hyperedge_is_drawn_and_two_members_make_a_band() {
    let dir = tempfile::tempdir().unwrap();
    let hyperedges = (0..150)
        .map(|k| json!({"label": format!("h{k}"), "nodes": [format!("n{}", 2 * k), format!("n{}", 2 * k + 1)]}))
        .collect::<Vec<_>>();
    let html = page(dir.path(), json!(hyperedges));
    let (meta, _) = meta_and_payload(&html);
    assert_eq!(meta["hyperedges"].as_array().unwrap().len(), 150);
    assert_eq!(meta["hyperedges_omitted"], false);
    let start = html.find("function drawHyperedges(").unwrap();
    let end = html[start + 1..].find("\n  function ").unwrap() + start + 1;
    let draw = &html[start..end];
    assert!(
        draw.contains("const limit = meta.hyperedges.length;"),
        "{draw}"
    );
    assert!(!draw.contains("hull.length < 3) continue"), "{draw}");
    assert!(draw.contains("hull.length >= 3"), "{draw}");
}

#[test]
fn the_payload_is_read_little_endian_on_any_host() {
    let dir = tempfile::tempdir().unwrap();
    let html = page(dir.path(), json!([]));
    assert!(
        html.contains("const littleEndian = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;")
    );
    for (name, getter) in [
        ("pos", "getFloat32"),
        ("labelOffsets", "getUint32"),
        ("edgeSrc", "getUint32"),
        ("edgeRelation", "getUint16"),
    ] {
        assert!(
            html.contains(&format!("const {name} = section(")) && html.contains(getter),
            "{name}"
        );
    }
}
