// Adapted from Graphify 0.9.128 (b2d70c5c), Apache-2.0; see NOTICE.md.
// Upstream: graphify/exporters/html_large.py
//! The Canvas renderer for large graphs (Graphify 0.9.121, 03340395 and
//! f6d6924d; community sidebar order 0.9.124, ccb36413).
//!
//! The vis-network page keeps the whole graph in a browser-side force
//! simulation, which a graph of tens of thousands of nodes makes unusable.
//! When a graph is above [`super::html::MAX_NODES_FOR_VIZ`] but the caller
//! allowed node-level output (an explicit node limit or a larger
//! `GRAPHICLE_VIZ_NODE_LIMIT`), [`super::html::to_html`] writes this page
//! instead: one self-contained file with
//!
//! * a compact little-endian binary payload (base64) instead of a large JS
//!   object graph, so `file://` keeps working without sidecar fetches;
//! * a deterministic community-packed layout computed here, so the browser
//!   never runs a force simulation;
//! * Canvas 2D drawing with viewport culling, sparse edges at low zoom and
//!   labels only for the best-connected nodes.
//!
//! The page loads nothing from the network. Every label, source path, file
//! type and relation is sanitized here, placed in the payload or in JSON
//! whose `<` is escaped, and written into the page by the script as text,
//! never as markup.
use super::{base::COMMUNITY_COLORS, common::*, html};
use crate::{Result, analyze, cluster::Communities, graph::Graph, paths, python_json, security};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, io::Write as _, path::Path};

const LEARNING_NONE: u8 = 0;
const LEARNING_PREFERRED: u8 = 1;
const LEARNING_CONTESTED: u8 = 2;
const LEARNING_OTHER: u8 = 3;
const LEARNING_STALE_BIT: u8 = 4;
// Layout constants (world units). The camera fits them to the viewport, so
// they only set relative spacing and cluster density.
const NODE_SPACING: f64 = 10.0;
const COMMUNITY_PAD: f64 = 2.0 * NODE_SPACING;
const ROW_WIDTH_FACTOR: f64 = 1.15;
const GOLDEN_ANGLE: f64 = 2.399963229728653;
/// Hyperedges beyond these counts are left out of the page (the stats line
/// says so).
const MAX_HYPEREDGES: usize = 200;
const MAX_HYPEREDGE_MEMBERS: usize = 5000;

const DOCUMENT_TEMPLATE: &str = include_str!("../assets/export_html/large.html.template");
const DOCUMENT_KEYS: [&str; 9] = [
    "{{TITLE}}",
    "{{STYLES}}",
    "{{NODE_COUNT}}",
    "{{EDGE_COUNT}}",
    "{{STATS}}",
    "{{META}}",
    "{{PAYLOAD}}",
    "{{LEGEND_ORDER_JS}}",
    "{{LARGE_SCRIPT}}",
];
/// The page's script: decodes the payload and draws it.
pub const LARGE_SCRIPT: &str = include_str!("../assets/export_html/large_script.js");

/// `str(value)` sanitized as a label: a null value reads `None`, as
/// upstream's `sanitize_label(str(...))` has it.
fn label_text(value: &Value) -> String {
    security::sanitize_label(&Value::String(string(value)))
}
/// `str(value or "")` sanitized.
fn optional_text(value: Option<&Value>) -> String {
    value
        .filter(|v| truth(v))
        .map(label_text)
        .unwrap_or_default()
}

/// `_large_layout`: a deterministic community-packed layout, linear in nodes
/// and communities. `node_community[i]` is node `i`'s community. Communities
/// are sorted by size (then by the text of their id) and shelf-packed as
/// padded squares; the nodes of each sit on a golden-angle spiral, so a
/// cluster is even and free of overlaps without a force simulation.
pub fn large_layout(graph: &Graph, node_community: &[i64]) -> Vec<(f64, f64)> {
    let mut members_by_cid: Vec<(i64, Vec<usize>)> = vec![];
    let mut slot = rustc_hash::FxHashMap::<i64, usize>::default();
    for i in 0..graph.nodes.len() {
        let cid = node_community.get(i).copied().unwrap_or(0);
        let at = *slot.entry(cid).or_insert_with(|| {
            members_by_cid.push((cid, vec![]));
            members_by_cid.len() - 1
        });
        members_by_cid[at].1.push(i);
    }
    members_by_cid.sort_by(|a, b| {
        b.1.len()
            .cmp(&a.1.len())
            .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
    });
    let sides = members_by_cid
        .iter()
        .map(|(_, members)| {
            2.0 * NODE_SPACING * (members.len().max(1) as f64).sqrt() + COMMUNITY_PAD
        })
        .collect::<Vec<_>>();
    let total_area = sides.iter().fold(0.0, |sum, side| sum + side * side);
    let row_width = (40.0 * NODE_SPACING).max(total_area.sqrt() * ROW_WIDTH_FACTOR);
    let mut positions = vec![(0.0, 0.0); graph.nodes.len()];
    let (mut x, mut y, mut row_h) = (0.0f64, 0.0f64, 0.0f64);
    for ((_, members), side) in members_by_cid.iter().zip(&sides) {
        if x > 0.0 && x + side > row_width {
            x = 0.0;
            y += row_h + COMMUNITY_PAD;
            row_h = 0.0;
        }
        let (cx, cy) = (x + side / 2.0, y + side / 2.0);
        x += side + COMMUNITY_PAD;
        row_h = row_h.max(*side);
        let n = members.len();
        for (i, node) in members.iter().enumerate() {
            positions[*node] = if n == 1 {
                (cx, cy)
            } else {
                let radius = NODE_SPACING * 0.72 * (i as f64 + 0.5).sqrt();
                let angle = i as f64 * GOLDEN_ANGLE;
                (cx + radius * angle.cos(), cy + radius * angle.sin())
            };
        }
    }
    positions
}

/// `_learning_code`: the learning status as a ring code, with a stale bit.
fn learning_code(entry: Option<&Value>) -> u8 {
    let Some(entry) = entry.filter(|e| truth(e)) else {
        return LEARNING_NONE;
    };
    let status = entry.get("status").map(string).unwrap_or_default();
    let mut code = match status.to_lowercase().as_str() {
        "preferred" => LEARNING_PREFERRED,
        "contested" => LEARNING_CONTESTED,
        "" => LEARNING_NONE,
        _ => LEARNING_OTHER,
    };
    if entry.get("stale").is_some_and(truth) {
        code |= LEARNING_STALE_BIT;
    }
    code
}

/// Interned strings: index 0 is the empty string.
struct Table {
    items: Vec<String>,
    ids: rustc_hash::FxHashMap<String, usize>,
}
impl Table {
    fn new() -> Self {
        Self {
            items: vec![String::new()],
            ids: [(String::new(), 0)].into_iter().collect(),
        }
    }
    fn id(&mut self, text: String) -> usize {
        if let Some(id) = self.ids.get(&text) {
            return *id;
        }
        self.items.push(text.clone());
        self.ids.insert(text, self.items.len() - 1);
        self.items.len() - 1
    }
}

/// The binary payload: magic, node and edge counts, then aligned sections.
struct Payload {
    buf: Vec<u8>,
    sections: Map<String, Value>,
}
impl Payload {
    fn add(&mut self, name: &str, data: &[u8], align: usize) {
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
        self.sections.insert(name.into(), json!(self.buf.len()));
        self.buf.extend_from_slice(data);
    }
}
fn bytes_u32(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn bytes_u16(values: &[u16]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn u32_of(value: usize, what: &str) -> Result<u32> {
    u32::try_from(value)
        .map_err(|_| format!("{what} {value} is too large for the large-graph HTML view").into())
}
fn u16_of(value: usize, what: &str) -> Result<u16> {
    u16::try_from(value).map_err(|_| {
        format!("{what} {value} is too large for the large-graph HTML view (at most 65535)").into()
    })
}

/// `_build_large_assets`: the page's metadata (counts, section offsets,
/// string tables, legend, hyperedges) and its binary payload.
pub fn build_large_assets(
    graph: &Graph,
    communities: &Communities,
    community_labels: &BTreeMap<i64, Value>,
    member_counts: &BTreeMap<i64, f64>,
    learning_overlay: &Value,
) -> Result<(Value, Vec<u8>)> {
    let node_community = assignments(graph, communities)
        .into_iter()
        .map(|c| c.unwrap_or(0))
        .collect::<Vec<_>>();
    let positions = large_layout(graph, &node_community);
    let mut sizes = BTreeMap::<i64, usize>::new();
    for cid in &node_community {
        *sizes.entry(*cid).or_default() += 1;
    }
    // Binary community ids are contiguous; the original ids only name the
    // legend's rows. Ordered by the text of the id, as upstream sorts them.
    let mut original_cids = sizes
        .keys()
        .chain(community_labels.keys())
        .copied()
        .collect::<Vec<_>>();
    original_cids.sort_by_key(|c| c.to_string());
    original_cids.dedup();
    let cid_to_u32 = original_cids
        .iter()
        .enumerate()
        .map(|(i, c)| (*c, i))
        .collect::<BTreeMap<_, _>>();

    let n = graph.nodes.len();
    let mut pos_values = Vec::with_capacity(n * 8);
    let mut comm_values = Vec::with_capacity(n);
    let mut degree_values = Vec::with_capacity(n);
    let mut source_values = Vec::with_capacity(n);
    let mut file_type_values = Vec::with_capacity(n);
    let mut learning_values = Vec::with_capacity(n);
    let mut label_offsets = vec![0u32];
    let mut label_blob = Vec::<u8>::new();
    let mut sources = Table::new();
    let mut file_types = Table::new();
    let mut relations = Table::new();
    let overlay = truth(learning_overlay).then_some(learning_overlay);
    for (i, node) in graph.nodes.iter().enumerate() {
        let mut label = label_text(node.attributes.get("label").unwrap_or(&node.id));
        if label.is_empty() {
            // The id, sanitized as a label is (upstream writes it raw).
            label = label_text(&node.id);
        }
        label_blob.extend_from_slice(label.as_bytes());
        label_offsets.push(u32_of(label_blob.len(), "Label text size")?);
        let (x, y) = positions[i];
        pos_values.extend_from_slice(&(x as f32).to_le_bytes());
        pos_values.extend_from_slice(&(y as f32).to_le_bytes());
        comm_values.push(u32_of(cid_to_u32[&node_community[i]], "Community")?);
        degree_values.push(u32_of(analyze::degree(graph, i), "Degree")?);
        let source = sources.id(optional_text(node.attributes.get("source_file")));
        source_values.push(u32_of(source, "Source file count")?);
        let file_type = file_types.id(optional_text(node.attributes.get("file_type")));
        file_type_values.push(u16_of(file_type, "File type count")?);
        let entry = overlay.and_then(|o| o.get(string(&node.id)));
        learning_values.push(learning_code(entry));
    }

    let mut edge_src = vec![];
    let mut edge_tgt = vec![];
    let mut edge_relation = vec![];
    let mut edge_confidence = vec![];
    for (u, v, edge) in graph.iter_edges() {
        let d = &edge.attributes;
        // The true direction from the `_src` / `_tgt` markers. A marker that
        // names no node of the graph is read from the other one: the edge
        // keeps both its ends (upstream falls back on each end alone, which
        // can turn the edge into a loop on one of them).
        let marker = |key: &str| d.get(key).and_then(|m| graph.node_index(m));
        let (src, tgt) = match (marker("_src"), marker("_tgt")) {
            (Some(s), Some(t)) => (s, t),
            (Some(s), None) if s == v && u != v => (v, u),
            (None, Some(t)) if t == u && u != v => (v, u),
            _ => (u, v),
        };
        edge_src.push(u32_of(src, "Node index")?);
        edge_tgt.push(u32_of(tgt, "Node index")?);
        let relation = relations.id(optional_text(d.get("relation")));
        edge_relation.push(u16_of(relation, "Relation count")?);
        let confidence = d
            .get("confidence")
            .map_or_else(|| "EXTRACTED".into(), string);
        edge_confidence.push(match confidence.to_uppercase().as_str() {
            "EXTRACTED" => 0u8,
            "INFERRED" => 1,
            _ => 2,
        });
    }
    let m = edge_src.len();

    // Hyperedges are cheap to include when the semantic pass produced only a
    // handful; above the limits they are all left out.
    let mut hyperedges = vec![];
    let mut omitted = false;
    let mut total_members = 0;
    if let Some(raw) = graph.attributes.get("hyperedges").and_then(Value::as_array) {
        for he in raw.iter().filter(|he| he.is_object()) {
            let mut members = vec![];
            let mut seen = std::collections::BTreeSet::new();
            if let Some(ids) = he.get("nodes").and_then(Value::as_array) {
                for id in ids {
                    if let Some(idx) = graph.node_index(id)
                        && seen.insert(idx)
                    {
                        members.push(idx);
                    }
                }
            }
            if members.len() < 2 {
                continue;
            }
            let name = he
                .get("label")
                .filter(|v| truth(v))
                .or_else(|| he.get("relation").filter(|v| truth(v)));
            let label = optional_text(name).replace('_', " ");
            total_members += members.len();
            hyperedges.push(json!({"label": label, "nodes": members}));
            if hyperedges.len() > MAX_HYPEREDGES || total_members > MAX_HYPEREDGE_MEMBERS {
                hyperedges.clear();
                omitted = true;
                break;
            }
        }
    }

    let mut legend = original_cids
        .iter()
        .map(|cid| {
            let size = sizes.get(cid).copied().unwrap_or(0) as i64;
            let count = if member_counts.is_empty() {
                size
            } else {
                member_counts.get(cid).map_or(size, |c| *c as i64)
            };
            let u32_id = cid_to_u32[cid];
            (count, u32_id, *cid)
        })
        .collect::<Vec<_>>();
    legend.sort_by_key(|(count, u32_id, _)| (-count, *u32_id));
    let legend = legend
        .into_iter()
        .map(|(count, u32_id, cid)| {
            json!({
                "cid": u32_id,
                "communityId": cid.to_string(),
                "color": COMMUNITY_COLORS[u32_id % COMMUNITY_COLORS.len()],
                "label": label_text(&community_name(Some(cid), community_labels)),
                "count": count,
            })
        })
        .collect::<Vec<_>>();

    let mut payload = Payload {
        buf: b"GFY1".to_vec(),
        sections: Map::new(),
    };
    payload
        .buf
        .extend_from_slice(&u32_of(n, "Node count")?.to_le_bytes());
    payload
        .buf
        .extend_from_slice(&u32_of(m, "Edge count")?.to_le_bytes());
    payload.add("positions", &pos_values, 4);
    payload.add("community", &bytes_u32(&comm_values), 4);
    payload.add("degree", &bytes_u32(&degree_values), 4);
    payload.add("source", &bytes_u32(&source_values), 4);
    payload.add("file_type", &bytes_u16(&file_type_values), 2);
    payload.add("learning", &learning_values, 1);
    payload.add("label_offsets", &bytes_u32(&label_offsets), 4);
    payload.add("label_blob", &label_blob, 1);
    payload.add("edge_src", &bytes_u32(&edge_src), 4);
    payload.add("edge_tgt", &bytes_u32(&edge_tgt), 4);
    payload.add("edge_relation", &bytes_u16(&edge_relation), 2);
    payload.add("edge_confidence", &edge_confidence, 1);

    let meta = json!({
        "version": 1,
        "renderer": "canvas-large",
        "node_count": n,
        "edge_count": m,
        "community_count": legend.len(),
        "sections": payload.sections,
        "label_blob_len": label_blob.len(),
        "sources": sources.items,
        "file_types": file_types.items,
        "relations": relations.items,
        "legend": legend,
        "hyperedges": hyperedges,
        "hyperedges_omitted": omitted,
    });
    Ok((meta, payload.buf))
}

/// `f"{n:,}"`: digits grouped by threes with commas.
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `to_large_html`: write the Canvas page for a large graph. `learning_overlay`
/// is the overlay already loaded (an explicit one, else the sidecar beside
/// the output); `options.community_labels` and `options.member_counts` name
/// and size the legend's rows. The title defaults to the output path's, as
/// the vis-network page's.
pub fn to_large_html(
    graph: &Graph,
    communities: &Communities,
    output: &Path,
    options: &html::HtmlOptions,
    learning_overlay: &Value,
    title: Option<&str>,
) -> Result<bool> {
    let title = title.map_or_else(
        || html::html_document_title(&output.to_string_lossy()),
        str::to_owned,
    );
    let (meta, payload) = build_large_assets(
        graph,
        communities,
        &options.community_labels,
        &options.member_counts,
        learning_overlay,
    )?;
    let count = |key: &str| meta[key].as_u64().unwrap_or(0) as usize;
    let (n, m, c) = (
        count("node_count"),
        count("edge_count"),
        count("community_count"),
    );
    let title_html = escape(&security::sanitize_label(&json!(title)));
    let stats = format!(
        "{} nodes &middot; {} edges &middot; {} communities<br><span id=\"render-note\">Canvas renderer &middot; binary payload{}</span>",
        thousands(n),
        thousands(m),
        thousands(c),
        if meta["hyperedges_omitted"] == true {
            " &middot; hyperedges omitted"
        } else {
            ""
        }
    );
    let (node_count, edge_count) = (thousands(n), thousands(m));
    paths::atomic_replace_output_with(
        output,
        |file| {
            let mut out = std::io::BufWriter::with_capacity(1 << 16, file);
            html::render_to(
                &mut out,
                DOCUMENT_TEMPLATE,
                &DOCUMENT_KEYS,
                &mut |out, key| match key {
                    0 => out.write_all(title_html.as_bytes()),
                    1 => out.write_all(html::html_styles().as_bytes()),
                    2 => out.write_all(node_count.as_bytes()),
                    3 => out.write_all(edge_count.as_bytes()),
                    4 => out.write_all(stats.as_bytes()),
                    // `json.dumps(ensure_ascii=False, separators=(",", ":"))`
                    // with every `<` escaped: a `<` byte is always the `<`
                    // character in UTF-8.
                    5 => python_json::write_compact(&mut html::ScriptSafe(&mut *out), &meta, false),
                    6 => {
                        let mut encoder = base64::write::EncoderWriter::new(
                            &mut *out,
                            &base64::engine::general_purpose::STANDARD,
                        );
                        encoder.write_all(&payload)?;
                        encoder.finish().map(|_| ())
                    }
                    7 => out.write_all(html::legend_order_js().as_bytes()),
                    _ => out.write_all(LARGE_SCRIPT.as_bytes()),
                },
            )?;
            std::io::Write::flush(&mut out)
        },
        &paths::SystemReplace,
    )
    .map_err(crate::Error::from)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(6001), "6,001");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn learning_codes_follow_status_and_staleness() {
        assert_eq!(learning_code(None), LEARNING_NONE);
        assert_eq!(learning_code(Some(&json!({}))), LEARNING_NONE);
        assert_eq!(
            learning_code(Some(&json!({"status": "Preferred"}))),
            LEARNING_PREFERRED
        );
        assert_eq!(
            learning_code(Some(&json!({"status": "contested", "stale": true}))),
            LEARNING_CONTESTED | LEARNING_STALE_BIT
        );
        assert_eq!(
            learning_code(Some(&json!({"status": "tentative"}))),
            LEARNING_OTHER
        );
    }

    /// The page template names every key once, and the script the page
    /// carries is the one the asset holds.
    #[test]
    fn template_keys_are_all_present() {
        for key in DOCUMENT_KEYS {
            assert_eq!(DOCUMENT_TEMPLATE.matches(key).count(), 1, "{key}");
        }
        assert!(LARGE_SCRIPT.contains("enableLegendReordering(legendEl)"));
        assert!(html::legend_order_js().starts_with("function enableLegendReordering("));
        assert!(html::legend_order_js().trim_end().ends_with('}'));
    }
}
