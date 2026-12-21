// Adapted from Graphify 0.9.132 (58c03c08, #6185), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_query_compound_seeds.py
//! A query naming a compound identifier in words ("the selection report")
//! seeds that identifier (SelectionReport): each pair of adjacent query
//! terms, joined the way an identifier joins them, is compared with the
//! label. A repeated word never invents a pair the user did not type.
use serde_json::{Value, json};

const QUESTION: &str = "how does migration build the selection report";

fn serve(action: &str, request: Value) -> Value {
    let mut request = request;
    request["operation"] = json!("serve");
    request["action"] = json!(action);
    graphicle::dispatch(&request).unwrap()
}

fn graph(nodes: &[(&str, &str, &str, &str)], links: &[(&str, &str)]) -> Value {
    json!({
        "directed": false, "multigraph": false, "graph": {},
        "nodes": nodes.iter().map(|(id, label, sf, loc)| json!({
            "id": id, "label": label, "source_file": sf, "source_location": loc,
        })).collect::<Vec<_>>(),
        "links": links.iter().map(|(a, b)| json!({"source": a, "target": b})).collect::<Vec<_>>(),
    })
}

fn report_graph() -> Value {
    graph(
        &[
            (
                "sr",
                "SelectionReport",
                "fork-core/SelectionReport.kt",
                "L69",
            ),
            ("sel", "Selection", "source-api/Filter.kt", "L28"),
            ("rep", "Report", "fork-core/SourceInventory.kt", "L31"),
            ("mig", "Migration", "app/Migration.kt", "L3"),
            ("render", ".render()", "fork-core/SelectionReport.kt", "L71"),
        ],
        &[("sr", "render"), ("sr", "mig")],
    )
}

fn score(g: &Value, question: &str, per_term: bool) -> Value {
    let terms = graphicle::query_terms::query_terms(question);
    serve(
        "score_query",
        json!({"graph": g, "terms": terms, "collect_per_term_seeds": per_term}),
    )
}

#[test]
fn compound_identifier_tops_the_combined_ranking() {
    let qs = score(&report_graph(), QUESTION, true);
    let ranked = qs["ranked"].as_array().unwrap();
    assert!(!ranked.is_empty(), "the query must score something");
    assert_eq!(ranked[0][1], "sr", "{qs}");
}

#[test]
fn compound_identifier_is_the_first_seed() {
    let g = report_graph();
    let qs = score(&g, QUESTION, true);
    let seeds = serve(
        "pick_seeds",
        json!({"graph": g, "scored": qs["ranked"], "best_seed_by_term": qs["best_seed_by_term"], "term_order": qs["term_order"]}),
    );
    assert_eq!(seeds[0], "sr", "{seeds}");
}

fn pair_graph() -> Value {
    graph(
        &[
            ("ls", "LookupStore", "core/LookupStore.kt", "L1"),
            ("cache", "Cache", "core/Cache.kt", "L1"),
        ],
        &[],
    )
}

#[test]
fn typed_adjacency_still_fires_the_compound() {
    let qs = score(&pair_graph(), "lookup store", false);
    assert_eq!(qs["ranked"][0][1], "ls", "{qs}");
}

#[test]
fn repeated_word_cannot_invent_a_compound_pair() {
    // "cache lookup cache store" never places "lookup" next to "store".
    let qs = score(&pair_graph(), "cache lookup cache store", false);
    let by_id = qs["ranked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p[1].as_str().unwrap().to_string(), p[0].as_f64().unwrap()))
        .collect::<std::collections::BTreeMap<_, _>>();
    assert!(by_id["ls"] < by_id["cache"], "{qs}");
}
