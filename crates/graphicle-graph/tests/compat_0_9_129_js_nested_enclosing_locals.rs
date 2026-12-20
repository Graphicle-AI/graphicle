// Adapted from Graphify 0.9.129 (d9b10c8e, #5935), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_js_nested_function_enclosing_locals.py
//! A named nested JS/TS function sees its enclosing functions' bindings: a
//! const, parameter or var of the enclosing function read inside `function
//! inner()` is not a free name linked to a same-named function elsewhere.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;

fn spec(suffix: &str) -> &'static str {
    if suffix == ".ts" {
        "export async function requestId(): Promise<string> { return 'x'; }\n"
    } else {
        "export async function requestId() { return 'x'; }\n"
    }
}

fn head(suffix: &str) -> &'static str {
    if suffix == ".ts" {
        "declare function submit(c: unknown): void;\n"
    } else {
        "function submit(c) {}\n"
    }
}

/// The calls and indirect calls into spec's `requestId()`.
fn edges_to_spec(suffix: &str, body: &str) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    let job = root.join("a").join(format!("job{suffix}"));
    let spec_path = root.join("b").join(format!("spec{suffix}"));
    fs::write(&job, format!("{}{body}", head(suffix))).unwrap();
    fs::write(&spec_path, spec(suffix)).unwrap();
    let r = extract(
        &[job, spec_path],
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(root.join(".cache")),
            ..Default::default()
        },
    )
    .unwrap();
    let spec_ids: BTreeSet<&str> = r["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["label"] == "requestId()"
                && n["source_file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with(&format!("spec{suffix}")))
        })
        .filter_map(|n| n["id"].as_str())
        .collect();
    r["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["target"].as_str().is_some_and(|t| spec_ids.contains(t))
                && matches!(e["relation"].as_str(), Some("indirect_call" | "calls"))
        })
        .cloned()
        .collect()
}

const CAPTURED: [(&str, &str); 6] = [
    (
        "issue_shorthand",
        "export function run(today) { const requestId = today;\n  function inner() { submit({ requestId }); } inner(); }\n",
    ),
    (
        "enclosing_param",
        "export function run(requestId) {\n  function inner() { submit(requestId); } inner(); }\n",
    ),
    (
        "enclosing_var",
        "export function run() { var requestId = 'a';\n  function inner() { submit(requestId); } inner(); }\n",
    ),
    (
        "enclosing_block_const",
        "export function run() { if (true) { const requestId = 'a';\n  function inner() { submit(requestId); } inner(); } }\n",
    ),
    (
        "two_levels",
        "export function run() { const requestId = 'a';\n  function mid() { function inner() { submit(requestId); } inner(); } mid(); }\n",
    ),
    (
        "local_shadows_import",
        "import { requestId } from '../b/spec';\nexport function run() { const requestId = 'a';\n  function inner() { submit(requestId); } inner(); }\n",
    ),
];

#[test]
fn enclosing_binding_is_not_linked_to_another_files_function() {
    for suffix in [".ts", ".js"] {
        for (case, body) in CAPTURED {
            let edges = edges_to_spec(suffix, body);
            assert!(edges.is_empty(), "{suffix} {case}: {edges:?}");
        }
    }
}

// Guards: these were right before and stay right.

#[test]
fn flat_function_local_still_has_no_edge() {
    for suffix in [".ts", ".js"] {
        let body = "export function flat() { const requestId = 'a'; submit({ requestId }); }\n";
        assert!(edges_to_spec(suffix, body).is_empty(), "{suffix}");
    }
}

fn relations(edges: &[Value]) -> Vec<&str> {
    edges
        .iter()
        .filter_map(|e| e["relation"].as_str())
        .collect()
}

#[test]
fn imported_function_passed_from_nested_function_keeps_its_edge() {
    for suffix in [".ts", ".js"] {
        let body = "import { requestId } from '../b/spec';\nexport function run() { function inner() { submit(requestId); } inner(); }\n";
        let edges = edges_to_spec(suffix, body);
        assert_eq!(relations(&edges), vec!["indirect_call"], "{suffix}");
    }
}

#[test]
fn sibling_functions_const_does_not_hide_the_import() {
    for suffix in [".ts", ".js"] {
        let body = "import { requestId } from '../b/spec';\nexport function other() { const requestId = 'x'; return requestId; }\nexport function run() { function inner() { submit(requestId); } inner(); }\n";
        let edges = edges_to_spec(suffix, body);
        assert_eq!(relations(&edges), vec!["indirect_call"], "{suffix}");
    }
}
