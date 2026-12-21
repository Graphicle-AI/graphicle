// Adapted from Graphify 0.9.132 (5c870f5f, #6056), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_inherited_this_calls.py
//! TypeScript and JavaScript `this.method()` in a class method binds the
//! class's own method, else the nearest base's, a static caller only a
//! static method; an external base fabricates nothing.
mod compat132;
use compat132::*;
use serde_json::Value;

fn calls(files: &[(&str, &str)]) -> (Value, Vec<Value>) {
    let c = Corpus::new();
    let result = c.run(files);
    let calls = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .cloned()
        .collect();
    (result, calls)
}

fn ids(calls: &[Value]) -> Vec<(String, String)> {
    let mut out = calls
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    out.sort();
    out
}

fn base_hit(files: &[(&str, &str)]) {
    let (r, c) = calls(files);
    let hits = c
        .iter()
        .filter(|e| {
            label_of(&r, e["source"].as_str().unwrap()) == ".run()"
                && label_of(&r, e["target"].as_str().unwrap()) == ".ping()"
        })
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 1, "{c:?}");
    assert_eq!(hits[0]["target"], "base_base_ping");
    assert_eq!(hits[0]["confidence"], "EXTRACTED");
}

#[test]
fn ts_cross_file_inherited_this_method_resolves_to_base() {
    base_hit(&[
        (
            "base.ts",
            "export class Base {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.ts",
            "import { Base } from \"./base\";\nexport class Child extends Base {\n  run() { return this.ping(); }\n}\n",
        ),
    ]);
}

#[test]
fn js_cross_file_inherited_this_method_resolves_to_base() {
    base_hit(&[
        (
            "base.js",
            "export class Base {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.js",
            "import { Base } from \"./base.js\";\nexport class Child extends Base {\n  run() { return this.ping(); }\n}\n",
        ),
    ]);
}

#[test]
fn ts_inherited_this_method_prefers_nearest_base() {
    let (_, c) = calls(&[
        (
            "grand.ts",
            "export class Grand {\n  ping() { return 1; }\n  deep() { return 2; }\n}\n",
        ),
        (
            "mid.ts",
            "import { Grand } from \"./grand\";\nexport class Mid extends Grand {\n  ping() { return 3; }\n}\n",
        ),
        (
            "child.ts",
            "import { Mid } from \"./mid\";\nexport class Child extends Mid {\n  run() { return this.ping() + this.deep(); }\n}\n",
        ),
    ]);
    let got = c
        .iter()
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["confidence"].as_str().unwrap().to_string(),
            )
        })
        .collect::<std::collections::BTreeSet<_>>();
    let want = [
        ("child_child_run", "grand_grand_deep", "EXTRACTED"),
        ("child_child_run", "mid_mid_ping", "EXTRACTED"),
    ]
    .iter()
    .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
    .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(got, want);
}

#[test]
fn ts_inherited_this_method_does_not_bypass_own_override() {
    let (_, c) = calls(&[
        (
            "base.ts",
            "export class Base {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.ts",
            "import { Base } from \"./base\";\nexport class Child extends Base {\n  ping() { return 2; }\n  run() { return this.ping(); }\n}\n",
        ),
    ]);
    assert_eq!(
        ids(&c),
        [(
            "child_child_run".to_string(),
            "child_child_ping".to_string()
        )]
    );
}

#[test]
fn ts_inherited_this_method_on_external_base_does_not_fabricate_edge() {
    let (_, c) = calls(&[
        (
            "other.ts",
            "export class Unrelated {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.ts",
            "export class Child extends ExternalBase {\n  run() { return this.ping(); }\n}\n",
        ),
    ]);
    assert!(c.is_empty(), "{c:?}");
}

#[test]
fn ts_static_this_method_does_not_bind_instance_only_base_method() {
    let (_, c) = calls(&[
        (
            "base.ts",
            "export class Base {\n  instanceOnly() { return 1; }\n  static shared() { return 2; }\n}\n",
        ),
        (
            "child.ts",
            "import { Base } from \"./base\";\nexport class Child extends Base {\n  static callInstance() { return this.instanceOnly(); }\n  static callStatic() { return this.shared(); }\n}\n",
        ),
    ]);
    assert_eq!(
        ids(&c),
        [(
            "child_child_callstatic".to_string(),
            "base_base_shared".to_string()
        )]
    );
}
