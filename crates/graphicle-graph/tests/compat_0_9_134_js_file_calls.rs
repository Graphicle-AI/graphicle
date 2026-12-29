//! Mirrors upstream `tests/test_js_module_level_anonymous_calls.py` as of
//! Graphify 0.9.134 (#6297): a call in a module-level anonymous closure has
//! the file as its caller, also when the file imports the callee.
mod compat133;
use compat133::*;
use serde_json::json;

const HELPER: &str = r#"export function helper(x: number) { return x; }
"#;
const SPEC: &str = r#"import { helper } from './helper';
declare function it(n: string, f: () => unknown): void;
it("does the thing", async () => {
  helper(1);
});
"#;

#[test]
fn same_file_call_inside_anonymous_top_level_closure_is_captured() {
    let r = run(&[(
        "spec.ts",
        r#"function helper(x: number) { return x; }
declare function it(n: string, f: () => unknown): void;
it("does the thing", async () => {
  helper(1);
});
"#,
    )]);
    assert!(calls(&r, "spec.ts", "helper()"));
}

#[test]
fn nested_anonymous_closures_both_attribute_to_the_file_node() {
    let r = run(&[(
        "spec.ts",
        r#"function helper(x: number) { return x; }
declare function it(n: string, f: () => unknown): void;
declare function register(p: string, h: (c: number) => unknown): void;
it("does the thing", async () => {
  register("/a", async (c) => { return helper(c); });
});
"#,
    )]);
    assert!(calls(&r, "spec.ts", "helper()"));
}

#[test]
fn named_enclosing_function_case_is_unaffected() {
    let r = run(&[(
        "spec.ts",
        r#"function helper(x: number) { return x; }
declare function register(p: string, h: (c: number) => unknown): void;
export function makeApp() {
  register("/a", async (c) => { return helper(c); });
}
"#,
    )]);
    assert!(calls(&r, "makeApp()", "helper()"));
    assert!(!calls(&r, "spec.ts", "helper()"));
}

#[test]
fn directly_imported_callee_keeps_both_edges() {
    let r = run(&[("helper.ts", HELPER), ("spec.ts", SPEC)]);
    assert!(calls(&r, "spec.ts", "helper()"));
    assert!(pairs(&r, "imports").contains(&("spec.ts".into(), "helper()".into())));
}

#[test]
fn built_graph_keeps_the_call_over_the_import() {
    for directed in [true, false] {
        for reverse in [true, false] {
            let mut r = run(&[("helper.ts", HELPER), ("spec.ts", SPEC)]);
            let (file, helper) = (id_of(&r, "spec.ts"), id_of(&r, "helper()"));
            if reverse {
                r["edges"].as_array_mut().unwrap().reverse();
            }
            let graph =
                graphicle::build::build_from_json(&mut r, directed, None, &mut Default::default())
                    .unwrap();
            let edges = graph.edges_between(&json!(file), &json!(helper));
            assert_eq!(edges.len(), 1);
            let attributes = &edges[0].attributes;
            assert_eq!(
                attributes.get("relation"),
                Some(&json!("calls")),
                "{directed} {reverse}"
            );
            assert_eq!(attributes.get("source_location"), Some(&json!("L4")));
        }
    }
}

#[test]
fn import_without_a_call_stays_an_import() {
    let r = run(&[
        ("helper.ts", HELPER),
        (
            "spec.ts",
            "import { helper } from './helper';\nexport const kept = [helper];\n",
        ),
    ]);
    assert!(!calls(&r, "spec.ts", "helper()"));
}

#[test]
fn same_named_function_that_is_not_imported_is_not_called() {
    let spec = SPEC.replace(
        "import { helper } from './helper';\n",
        "declare const helper: (x: number) => number;\n",
    );
    let r = run(&[("helper.ts", HELPER), ("spec.ts", &spec)]);
    assert!(!calls(&r, "spec.ts", "helper()"));
}

/// An incremental run gives the graph of a full build, and keeps the call.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let edited = format!("{SPEC}// edited\n");
    let moved = format!("// moved\n{HELPER}");
    let (_, edges) = matches_full_build(
        &[("helper.ts", HELPER), ("spec.ts", SPEC)],
        &[
            &[("spec.ts", Some(&edited))],
            &[("helper.ts", Some(&moved))],
        ],
    );
    assert!(
        edges.contains(&edge("spec", "helper_helper", "calls", "EXTRACTED")),
        "{edges:?}"
    );
}
