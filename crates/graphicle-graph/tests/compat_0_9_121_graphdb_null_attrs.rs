// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_graphdb_null_attrs.py
//! Null or empty `file_type` and `relation` attributes in the graph DB
//! exporters (Graphify 0.9.121, adca4a87). Upstream records Cypher through
//! fake SDK clients; here the statement plans each push sends are checked.
use graphicle::cluster::Communities;
use graphicle::exporters::graphdb::{
    Statement, distinct_node_labels, falkordb_query_plan, query_plan,
};
use graphicle::graph::Graph;
use serde_json::{Map, Value, json};

fn attrs(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn none() -> Communities {
    Communities::new()
}

fn null_attr_graph() -> Graph {
    let mut g = Graph::new(false, false);
    g.add_node(
        json!("n1"),
        attrs(json!({"label": null, "file_type": null})),
    )
    .unwrap();
    g.add_node(
        json!("n2"),
        attrs(json!({"label": "ok", "file_type": "code"})),
    )
    .unwrap();
    g.add_edge(
        json!("n1"),
        json!("n2"),
        None,
        attrs(json!({"relation": null})),
    )
    .unwrap();
    g
}

#[test]
fn distinct_node_labels_handles_none_file_type() {
    let mut g = Graph::new(false, false);
    g.add_node(
        json!("n1"),
        attrs(json!({"label": null, "file_type": null})),
    )
    .unwrap();
    g.add_node(
        json!("n2"),
        attrs(json!({"label": "foo", "file_type": "code"})),
    )
    .unwrap();
    assert_eq!(distinct_node_labels(&g).unwrap(), ["Code", "Entity"]);
}

fn check(plan: &[Statement], index: &str) {
    let cyphers = plan.iter().map(|s| s.query.as_str()).collect::<Vec<_>>();
    assert!(cyphers.contains(&index), "{cyphers:#?}");
    assert!(cyphers.iter().any(|c| c.starts_with("MERGE (n:Entity ")));
    assert!(
        cyphers
            .iter()
            .any(|c| c.contains("MERGE (a)-[r:RELATED_TO]->(b)"))
    );
    let n1 = plan
        .iter()
        .find(|s| s.query.starts_with("MERGE (n:Entity "))
        .unwrap();
    assert_eq!(n1.params["props"], json!({"id": "n1"}));
    assert_eq!(
        plan.iter()
            .filter(|s| s.query.contains("MERGE (n:"))
            .count(),
        2
    );
    assert_eq!(
        plan.iter()
            .filter(|s| s.query.contains("MERGE (a)"))
            .count(),
        1
    );
}

#[test]
fn push_to_neo4j_handles_null_file_type_label_and_relation() {
    let plan = query_plan(&null_attr_graph(), &none()).unwrap();
    check(&plan, "CREATE INDEX IF NOT EXISTS FOR (n:Entity) ON (n.id)");
}

#[test]
fn push_to_falkordb_handles_null_file_type_label_and_relation() {
    let plan = falkordb_query_plan(&null_attr_graph(), &none()).unwrap();
    check(&plan, "CREATE INDEX FOR (n:Entity) ON (n.id)");
}

#[test]
fn push_handles_empty_string_file_type_and_relation() {
    let mut g = Graph::new(false, false);
    g.add_node(json!("a"), attrs(json!({"label": "a", "file_type": ""})))
        .unwrap();
    g.add_node(json!("b"), attrs(json!({"label": "b", "file_type": ""})))
        .unwrap();
    g.add_edge(json!("a"), json!("b"), None, attrs(json!({"relation": ""})))
        .unwrap();
    for plan in [
        query_plan(&g, &none()).unwrap(),
        falkordb_query_plan(&g, &none()).unwrap(),
    ] {
        assert!(plan.iter().any(|s| s.query.starts_with("MERGE (n:Entity ")));
        assert!(
            plan.iter()
                .any(|s| s.query.contains("MERGE (a)-[r:RELATED_TO]->(b)"))
        );
    }
}

#[test]
fn a_null_stored_direction_falls_back_to_the_edge_ends() {
    let mut g = Graph::new(false, false);
    g.add_node(json!("a"), attrs(json!({"file_type": "code"})))
        .unwrap();
    g.add_node(json!("b"), attrs(json!({"file_type": "code"})))
        .unwrap();
    g.add_edge(
        json!("a"),
        json!("b"),
        None,
        attrs(json!({"relation": "calls", "_src": null, "_tgt": null})),
    )
    .unwrap();
    let plan = query_plan(&g, &none()).unwrap();
    let edge = plan.iter().find(|s| s.query.contains("MERGE (a)")).unwrap();
    assert_eq!(edge.params["src"], "a");
    assert_eq!(edge.params["tgt"], "b");
}
