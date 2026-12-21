// Adapted from Graphify 0.9.132 (7673a74b, #6057), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_new_chained_calls.py
//! TypeScript and JavaScript `new X().m()` and `new ns.X().m()` bind `.m()`
//! on the constructed type (INFERRED); a shadowed constructor, an external
//! namespace or an undeclared type binds nothing and parks nothing.
mod compat132;
use compat132::*;
use std::collections::BTreeSet;

fn calls(files: &[(&str, &str)]) -> BTreeSet<(String, String, String)> {
    let c = Corpus::new();
    let result = c.run(files);
    edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                e["source"].as_str().unwrap().to_string(),
                e["target"].as_str().unwrap().to_string(),
                e["confidence"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn has(calls: &BTreeSet<(String, String, String)>, s: &str, t: &str) -> bool {
    calls.contains(&(s.to_string(), t.to_string(), "INFERRED".to_string()))
}

const BASE: &str = "export class Base {\n  ping() { return 1; }\n}\n";

#[test]
fn ts_cross_file_new_chained_method_resolves() {
    let c = calls(&[
        ("base.ts", BASE),
        (
            "main.ts",
            "import { Base } from \"./base\";\nexport function run() { return new Base().ping(); }\n",
        ),
    ]);
    assert!(has(&c, "main_run", "base_base_ping"), "{c:?}");
}

#[test]
fn js_cross_file_new_chained_method_resolves() {
    let c = calls(&[
        ("base.js", BASE),
        (
            "main.js",
            "import { Base } from \"./base.js\";\nexport function run() { return new Base().ping(); }\n",
        ),
    ]);
    assert!(has(&c, "main_run", "base_base_ping"), "{c:?}");
}

#[test]
fn ts_new_namespace_qualified_chained_method_resolves() {
    let c = calls(&[
        ("base.ts", BASE),
        (
            "main.ts",
            "import * as ns from \"./base\";\nexport function run() { return new ns.Base().ping(); }\n",
        ),
    ]);
    assert!(has(&c, "main_run", "base_base_ping"), "{c:?}");
}

#[test]
fn ts_shadowed_ctor_name_does_not_bind_chained_method() {
    let c = calls(&[
        ("base.ts", BASE),
        (
            "main.ts",
            "import { Base } from \"./base\";\nexport function run(Base: any) { return new Base().ping(); }\n",
        ),
    ]);
    assert!(!has(&c, "main_run", "base_base_ping"), "{c:?}");
}

#[test]
fn ts_external_new_chained_method_does_not_fabricate_edge() {
    let c = calls(&[
        (
            "other.ts",
            "export class Unrelated {\n  ping() { return 1; }\n}\n",
        ),
        (
            "main.ts",
            "export function run() { return new ExternalBase().ping(); }\n",
        ),
    ]);
    assert!(c.is_empty(), "{c:?}");
}

#[test]
fn ts_new_this_property_ctor_does_not_bind_top_level_class() {
    let c = calls(&[
        ("base.ts", BASE),
        (
            "main.ts",
            "import { Base } from \"./base\";\nexport class Runner {\n  Base = Base;\n  run() { return new this.Base().ping(); }\n  runControl() { return new Base().ping(); }\n}\n",
        ),
    ]);
    assert!(has(&c, "main_runner_runcontrol", "base_base_ping"), "{c:?}");
    assert!(!has(&c, "main_runner_run", "base_base_ping"), "{c:?}");
}

#[test]
fn ts_new_external_namespace_does_not_bind_local_imported_class() {
    let c = calls(&[
        ("base.ts", BASE),
        (
            "main.ts",
            "import { Base } from \"./base\";\nimport * as ext from \"external-pkg\";\nexport function run() {\n  void Base;\n  return new ext.Base().ping();\n}\n",
        ),
    ]);
    assert!(!has(&c, "main_run", "base_base_ping"), "{c:?}");
}

#[test]
fn ts_new_undeclared_uppercase_ctor_is_not_parked() {
    let c = Corpus::new();
    let result = c.run(&[(
        "main.ts",
        "export function run() { return new ExternalBase().ping(); }\n",
    )]);
    let run = nodes(&result)
        .iter()
        .find(|n| n["id"] == "main_run")
        .unwrap();
    assert!(
        run["metadata"]["unresolved_calls"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "{run}"
    );
}

#[test]
fn ts_new_lowercase_param_does_not_bind_class() {
    let c = calls(&[
        ("base.ts", "export class Foo {\n  ping() { return 1; }\n}\n"),
        (
            "main.ts",
            "import { Foo } from \"./base\";\nexport function run(foo: any) { return new foo().ping(); }\nexport function runControl() { return new Foo().ping(); }\n",
        ),
    ]);
    assert!(has(&c, "main_runcontrol", "base_foo_ping"), "{c:?}");
    assert!(!has(&c, "main_run", "base_foo_ping"), "{c:?}");
}

#[test]
fn ts_new_namespace_not_hidden_by_local_class_named_var() {
    let c = calls(&[
        ("base.ts", BASE),
        (
            "main.ts",
            "import * as ns from \"./base\";\nexport function run() {\n  const Base = 1;\n  void Base;\n  return new ns.Base().ping();\n}\n",
        ),
    ]);
    assert!(has(&c, "main_run", "base_base_ping"), "{c:?}");
}
