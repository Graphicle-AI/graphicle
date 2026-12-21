// Adapted from Graphify 0.9.132 (01842b2d, #6055), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_super_method_calls.py
//! TypeScript and JavaScript `super.method()` binds the method on the
//! caller's class's base chain; an external base fabricates nothing.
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

fn hits<'a>(result: &Value, calls: &'a [Value], from: &str, to: &str) -> Vec<&'a Value> {
    calls
        .iter()
        .filter(|e| {
            label_of(result, e["source"].as_str().unwrap()) == from
                && label_of(result, e["target"].as_str().unwrap()) == to
        })
        .collect()
}

#[test]
fn ts_cross_file_super_method_resolves_to_base() {
    let (r, c) = calls(&[
        (
            "base.ts",
            "export class Base {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.ts",
            "import { Base } from \"./base\";\nexport class Child extends Base {\n  run() { return super.ping(); }\n}\n",
        ),
    ]);
    let h = hits(&r, &c, ".run()", ".ping()");
    assert_eq!(h.len(), 1, "{c:?}");
    assert_eq!(h[0]["confidence"], "EXTRACTED");
    assert_eq!(h[0]["target"], "base_base_ping");
}

#[test]
fn ts_same_file_overriding_super_method_skips_self() {
    let (r, c) = calls(&[(
        "a.ts",
        "export class Base {\n  ping() { return 1; }\n}\nexport class Child extends Base {\n  ping() { return super.ping(); }\n}\n",
    )]);
    let h = c
        .iter()
        .filter(|e| label_of(&r, e["target"].as_str().unwrap()) == ".ping()")
        .collect::<Vec<_>>();
    assert_eq!(h.len(), 1, "{c:?}");
    assert_eq!(h[0]["source"], "a_child_ping");
    assert_eq!(h[0]["target"], "a_base_ping");
    assert_eq!(h[0]["confidence"], "EXTRACTED");
}

#[test]
fn js_cross_file_super_method_resolves_to_base() {
    let (r, c) = calls(&[
        (
            "base.js",
            "export class Base {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.js",
            "import { Base } from \"./base.js\";\nexport class Child extends Base {\n  run() { return super.ping(); }\n}\n",
        ),
    ]);
    let h = hits(&r, &c, ".run()", ".ping()");
    assert_eq!(h.len(), 1, "{c:?}");
    assert_eq!(h[0]["target"], "base_base_ping");
    assert_eq!(h[0]["confidence"], "EXTRACTED");
}

#[test]
fn ts_multi_level_super_method_walks_inheritance_chain() {
    let (_, c) = calls(&[
        (
            "grand.ts",
            "export class Grand {\n  deep() { return 1; }\n}\n",
        ),
        (
            "mid.ts",
            "import { Grand } from \"./grand\";\nexport class Mid extends Grand {}\n",
        ),
        (
            "child.ts",
            "import { Mid } from \"./mid\";\nexport class Child extends Mid {\n  run() { return super.deep(); }\n}\n",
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
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        [(
            "child_child_run".to_string(),
            "grand_grand_deep".to_string(),
            "EXTRACTED".to_string()
        )]
    );
}

#[test]
fn ts_super_method_on_external_base_does_not_fabricate_edge() {
    let (_, c) = calls(&[
        (
            "other.ts",
            "export class Unrelated {\n  ping() { return 1; }\n}\n",
        ),
        (
            "child.ts",
            "export class Child extends ExternalBase {\n  run() { return super.ping(); }\n}\n",
        ),
    ]);
    assert!(c.is_empty(), "{c:?}");
}
