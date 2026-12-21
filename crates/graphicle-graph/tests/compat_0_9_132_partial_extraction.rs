// Adapted from Graphify 0.9.132 (92731632, #6182), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_partial_extraction_persistence.py
//! Partial extraction is a durable property of the graph: the record rides
//! on the file node (`partial_extraction`), and the terse `def` and
//! `outline` lookups warn whenever an answer touches a partially extracted
//! file.
mod compat132;
use compat132::*;
use graphicle::terse::{TerseGraph, cmd_def, cmd_outline};
use serde_json::json;

#[test]
fn extract_stamps_the_file_node() {
    // An unclosed table constructor swallowing the function that follows it.
    let c = Corpus::new();
    let f = c.write("broken.lua", "local t = {\nfunction f() end\n");
    let result = c.extract(&[f]);
    let file_nodes = labelled(&result, "broken.lua");
    assert!(!file_nodes.is_empty(), "the file node itself must exist");
    let info = &file_nodes[0]["partial_extraction"];
    assert!(info.is_object(), "{result:#}");
    assert!(info["error_line"].is_u64(), "{info}");
    assert_eq!(
        info["symbols_extracted"].as_u64().unwrap() as usize,
        nodes(&result).len() - 1
    );
}

#[test]
fn extract_leaves_clean_files_unstamped() {
    let c = Corpus::new();
    let f = c.write("fine.py", "def ok():\n    return 1\n");
    let result = c.extract(&[f]);
    assert!(
        nodes(&result)
            .iter()
            .all(|n| n.get("partial_extraction").is_none())
    );
}

fn graph() -> TerseGraph {
    TerseGraph::new(
        &json!({
            "nodes": [
                {"id": "broken_lua", "label": "broken.lua", "file_type": "code",
                 "source_file": "broken.lua", "source_location": "L1",
                 "partial_extraction": {"error_line": 2, "symbols_extracted": 3}},
                {"id": "broken_lua_f", "label": "f", "file_type": "code",
                 "source_file": "broken.lua", "source_location": "L5"},
                {"id": "fine_py", "label": "fine.py", "file_type": "code",
                 "source_file": "fine.py", "source_location": "L1"},
                {"id": "fine_py_ok", "label": "ok", "file_type": "code",
                 "source_file": "fine.py", "source_location": "L1"},
            ],
            "links": [],
        }),
        std::path::Path::new("."),
    )
}

#[test]
fn terse_graph_indexes_partial_files() {
    let g = graph();
    assert_eq!(g.partial_files()["broken.lua"]["error_line"], 2);
    assert!(!g.partial_files().contains_key("fine.py"));
}

#[test]
fn outline_warns_for_a_partial_file() {
    let a = cmd_outline(&graph(), "broken.lua");
    assert_eq!(a.code, 0);
    assert!(a.err.contains("partially extracted"), "{}", a.err);
    assert!(a.err.contains("broken.lua"), "{}", a.err);
}

#[test]
fn outline_stays_silent_for_a_clean_file() {
    let a = cmd_outline(&graph(), "fine.py");
    assert_eq!(a.code, 0);
    assert!(!a.err.contains("partially extracted"), "{}", a.err);
}

#[test]
fn def_warns_when_the_symbol_lives_in_a_partial_file() {
    let a = cmd_def(&graph(), "f");
    assert_eq!(a.code, 0);
    assert!(a.err.contains("partially extracted"), "{}", a.err);
}

#[test]
fn def_not_found_mentions_partial_files() {
    // A missing symbol may be missing because its file was partial; the
    // not-found answer must not present the graph as complete.
    let a = cmd_def(&graph(), "never_extracted");
    assert_ne!(a.code, 0);
    assert!(a.err.contains("1 partially extracted file(s)"), "{}", a.err);
}
