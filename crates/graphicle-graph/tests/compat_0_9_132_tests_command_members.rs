// Adapted from Graphify 0.9.132 (682c2818, #6183), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_tests_command_members.py
//! `tests NAME` finds the tests that exercise a type's members (`method`
//! and `contains` edges, walked transitively), never expands a file node,
//! and still reports when no test calls the type.
use graphicle::terse::{TerseGraph, cmd_tests};
use serde_json::{Value, json};
use std::path::Path;

const MAIN: &str = "fork-core/src/main/kotlin/fork/core/migration/SelectionReport.kt";
const TEST: &str = "fork-core/src/test/kotlin/fork/core/migration/SelectionReportTest.kt";
const APP: &str = "app/src/main/java/mihon/feature/migration/list/MigrationListViewModel.kt";

fn graph(raw: Value) -> TerseGraph {
    TerseGraph::new(&raw, Path::new("."))
}

fn n(id: &str, label: &str, sf: &str, loc: &str) -> Value {
    json!({"id": id, "label": label, "file_type": "code", "source_file": sf, "source_location": loc})
}

fn call(s: &str, t: &str, sf: &str, loc: &str) -> Value {
    json!({"source": s, "target": t, "relation": "calls", "source_file": sf, "source_location": loc})
}

#[test]
fn member_calls_from_test_files_are_found() {
    let g = graph(json!({
        "nodes": [
            n("sr", "SelectionReport", MAIN, "L51"),
            n("sr_render", ".render()", MAIN, "L63"),
            n("test_winner", ".`the winner is marked`()", TEST, "L40"),
            n("vm_build", ".buildSelectionReport()", APP, "L539"),
        ],
        "links": [
            {"source": "sr", "target": "sr_render", "relation": "method"},
            call("test_winner", "sr_render", TEST, "L44"),
            // A production caller of the same member is not a test.
            call("vm_build", "sr_render", APP, "L539"),
        ],
    }));
    let a = cmd_tests(&g, "SelectionReport");
    assert_eq!(a.code, 0);
    assert!(a.out.contains(TEST), "{}", a.out);
    assert!(!a.out.contains(APP), "{}", a.out);
}

#[test]
fn nested_class_member_calls_are_found() {
    let g = graph(json!({
        "nodes": [
            n("sr", "SelectionReport", MAIN, "L51"),
            n("sr_inner", "SelectionReport.Winner", MAIN, "L55"),
            n("sr_mark", ".mark()", MAIN, "L58"),
            n("test_winner", ".`the winner is marked`()", TEST, "L40"),
        ],
        "links": [
            {"source": "sr", "target": "sr_inner", "relation": "contains"},
            {"source": "sr_inner", "target": "sr_mark", "relation": "method"},
            call("test_winner", "sr_mark", TEST, "L44"),
        ],
    }));
    let a = cmd_tests(&g, "SelectionReport");
    assert_eq!(a.code, 0);
    assert!(a.out.contains(TEST), "{}", a.out);
}

#[test]
fn file_node_is_not_expanded_to_its_symbols() {
    let g = graph(json!({
        "nodes": [
            n("file_sr", "SelectionReport.kt", MAIN, "L1"),
            n("sr_render", ".render()", MAIN, "L63"),
            n("test_winner", ".`the winner is marked`()", TEST, "L40"),
        ],
        "links": [
            {"source": "file_sr", "target": "sr_render", "relation": "contains"},
            call("test_winner", "sr_render", TEST, "L44"),
        ],
    }));
    let a = cmd_tests(&g, "SelectionReport.kt");
    assert_eq!(a.code, 0);
    assert!(a.out.contains("no tests found"), "{}", a.out);
}

#[test]
fn member_lookup_still_reports_when_no_tests_exist() {
    let g = graph(json!({
        "nodes": [
            n("sr", "SelectionReport", MAIN, "L51"),
            n("sr_render", ".render()", MAIN, "L63"),
            n("vm_build", ".buildSelectionReport()", APP, "L539"),
        ],
        "links": [
            {"source": "sr", "target": "sr_render", "relation": "method"},
            call("vm_build", "sr_render", APP, "L539"),
        ],
    }));
    let a = cmd_tests(&g, "SelectionReport");
    assert_eq!(a.code, 0);
    assert!(a.out.contains("no tests found"), "{}", a.out);
}
