// Adapted from Graphify 0.9.130 (fb2ba5b6, #6040), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_pg_introspect.py
//! Foreign keys are emitted right after the tables, so a view body the SQL
//! grammar can only parse through error recovery cannot swallow the
//! ALTER TABLE statements after it and drop their `references` edges.
use graphicle::pg_introspect::{Catalog, extract_catalog};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The label tree-sitter reads for a quoted identifier: `"schema"."name"`.
fn q(schema: &str, name: &str) -> String {
    format!("\"{schema}\".\"{name}\"")
}

/// A view body in the shape pg_get_viewdef writes for chained joins: each
/// join wraps the previous ones in another pair of parentheses.
fn nested_joins(depth: usize) -> String {
    let joins: String = (1..=depth)
        .map(|i| format!(" LEFT JOIN public.j{i} ON ((j{i}.id = j0.id)))"))
        .collect();
    format!(" SELECT j0.id FROM {}public.j0{joins}", "(".repeat(depth))
}

#[test]
fn fk_edges_survive_unparseable_view_bodies() {
    for view_body in [nested_joins(10), " SELECT ((((( 1".to_string()] {
        let n = 6;
        let catalog = Catalog {
            tables: (0..=n)
                .map(|i| vec![json!("public"), json!(format!("t{i}")), json!("BASE TABLE")])
                .collect(),
            views: vec![vec![json!("public"), json!("overview"), json!(view_body)]],
            routines: vec![],
            fks: (0..n)
                .map(|i| {
                    vec![
                        json!(format!("fk{i}")),
                        json!("public"),
                        json!(format!("t{i}")),
                        json!(["ref_id"]),
                        json!("public"),
                        json!(format!("t{}", i + 1)),
                        json!(["id"]),
                    ]
                })
                .collect(),
        };
        let mut info = Map::new();
        info.insert("host".into(), json!("myhost"));
        info.insert("dbname".into(), json!("mydb"));
        let res = extract_catalog(&catalog, &info).unwrap();
        let labels: BTreeMap<&str, &str> = res["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| {
                (
                    n["id"].as_str().unwrap_or(""),
                    n["label"].as_str().unwrap_or(""),
                )
            })
            .collect();
        let pairs: BTreeSet<(String, String)> = res["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "references")
            .map(|e: &Value| {
                (
                    labels[e["source"].as_str().unwrap()].to_string(),
                    labels[e["target"].as_str().unwrap()].to_string(),
                )
            })
            .collect();
        let expected: BTreeSet<(String, String)> = (0..n)
            .map(|i| {
                (
                    q("public", &format!("t{i}")),
                    q("public", &format!("t{}", i + 1)),
                )
            })
            .collect();
        assert_eq!(pairs, expected);
    }
}
