// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_edge_also_seen.py
//! A different relation that replaces a stored edge keeps only its own
//! evidence: no also_seen, score or line of the replaced edge (Graphify
//! 0.9.121, edbb8142, b6d035f9, ede7f2e6).
use graphicle::api::{ExtractOptions, extract};
use graphicle::build::{Diagnostics, build_from_json, edge_data};
use serde_json::{Value, json};
use std::fs;

fn module(id: &str, source_file: &str) -> Value {
    json!({"id": id, "label": source_file, "file_type": "code", "source_file": source_file})
}

#[test]
fn different_relation_replacing_an_edge_does_not_inherit_its_also_seen() {
    let site = |relation: &str, line: &str| {
        json!({"source": "lib_index", "target": "lib_x", "relation": relation,
               "confidence": "EXTRACTED", "source_file": "lib/index.ts", "source_location": line})
    };
    let mut ext = json!({
        "nodes": [module("lib_index", "lib/index.ts"), module("lib_x", "lib/x.ts")],
        "edges": [site("imports_from", "L1"), site("imports_from", "L2"), site("re_exports", "L1")],
        "hyperedges": [],
    });
    let mut d = Diagnostics::default();
    let g = build_from_json(&mut ext, false, None, &mut d).unwrap();
    let attrs = edge_data(&g, &json!("lib_index"), &json!("lib_x")).unwrap();
    assert_eq!(attrs.get("relation"), Some(&json!("re_exports")));
    assert_eq!(attrs.get("source_location"), Some(&json!("L1")));
    assert_eq!(attrs.get("also_seen"), None);
}

#[test]
fn different_relation_replacing_an_edge_does_not_inherit_its_score_or_location() {
    let mut ext = json!({
        "nodes": [module("a", "a.py"), module("b", "b.py")],
        "edges": [
            {"source": "a", "target": "b", "relation": "imports_from", "confidence": "EXTRACTED",
             "confidence_score": 0.4, "source_file": "a.py", "source_location": "L7"},
            {"source": "a", "target": "b", "relation": "re_exports", "confidence": "EXTRACTED",
             "source_file": "a.py"},
        ],
        "hyperedges": [],
    });
    let mut d = Diagnostics::default();
    let g = build_from_json(&mut ext, false, None, &mut d).unwrap();
    let attrs = edge_data(&g, &json!("a"), &json!("b")).unwrap();
    assert_eq!(attrs.get("relation"), Some(&json!("re_exports")));
    assert_eq!(attrs.get("confidence_score"), None);
    assert_eq!(attrs.get("source_location"), None);
}

/// The file-level `re_exports` link of a node-link graph, without the
/// `_src`/`_tgt` bookkeeping.
fn barrel_link(graph: &Value) -> Value {
    let links = graph["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["relation"] == "re_exports" && l["context"] == "export")
        .collect::<Vec<_>>();
    assert_eq!(
        links.len(),
        1,
        "expected one file-level re_exports edge, got {links:?}"
    );
    let mut link = links[0].clone();
    let map = link.as_object_mut().unwrap();
    map.remove("_src");
    map.remove("_tgt");
    link
}

#[test]
fn ts_barrel_reexport_edge_is_a_fixed_point_of_the_build() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("lib")).unwrap();
    let x = root.join("lib/x.ts");
    let index = root.join("lib/index.ts");
    fs::write(&x, "export function alpha() { return 1 }\n").unwrap();
    fs::write(
        &index,
        "export * from './x';\nexport { alpha as first } from './x';\n",
    )
    .unwrap();
    let mut ext = extract(
        &[x, index],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut d = Diagnostics::default();
    let g = build_from_json(&mut ext, false, Some(&root), &mut d).unwrap();
    let data = g.to_node_link("links");
    let first = barrel_link(&data);
    assert!(first.get("also_seen").is_none(), "{first}");
    let mut links = data["links"].as_array().unwrap().clone();
    for link in &mut links {
        let map = link.as_object_mut().unwrap();
        map.remove("_src");
        map.remove("_tgt");
    }
    let mut again = json!({"nodes": data["nodes"], "edges": links, "hyperedges": []});
    let g2 = build_from_json(&mut again, false, Some(&root), &mut d).unwrap();
    assert_eq!(barrel_link(&g2.to_node_link("links")), first);
}
