//! Mirrors upstream `tests/test_ts_bare_call_not_class_method.py` (Graphify
//! 0.9.134, #6298): a bare JavaScript or TypeScript call never binds to a
//! class method, which only `this.m()` or `obj.m()` can reach.
mod compat133;
use compat133::*;
use serde_json::Value;

/// `(caller@file, callee@file, confidence)` of every call, sorted.
fn calls_of(r: &Value) -> Vec<(String, String, String)> {
    let name = |id: &Value| {
        let id = id.as_str().unwrap();
        format!("{}@{}", label_of(r, id), source_of(r, id))
    };
    let mut calls: Vec<_> = edges(r)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .map(|e| {
            (
                name(&e["source"]),
                name(&e["target"]),
                e["confidence"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    calls.sort();
    calls
}

fn check(files: &[(&str, &str)], expected: &[(&str, &str)]) {
    let corpus = Corpus::new();
    let paths = write_all(&corpus, files);
    let found = calls_of(&corpus.extract(&paths));
    let expected: Vec<(String, String, String)> = expected
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string(), "EXTRACTED".to_string()))
        .collect();
    assert_eq!(found, expected);
}

/// The case of #6298: only `this.fetch()` links to `HttpBase.fetch`.
#[test]
fn ts_bare_fetch_does_not_link_to_inherited_or_imported_class_method() {
    check(
        &[
            (
                "src/base.ts",
                r#"export abstract class HttpBase {
  async fetch(url: string): Promise<string> {
    return url;
  }
}
"#,
            ),
            (
                "src/child.ts",
                r#"import { HttpBase } from "./base";
export class Child extends HttpBase {
  async viaThis() { return this.fetch("/a"); }
  async viaGlobal() { return fetch("https://example.com"); }
}
"#,
            ),
            (
                "src/helper.ts",
                r#"import { HttpBase } from "./base";
export async function helper() { return fetch("https://example.com"); }
export class Other extends HttpBase {}
"#,
            ),
            (
                "src/plain.ts",
                r#"import { HttpBase } from "./base";
export async function plain(_x: HttpBase) { return fetch("https://example.com"); }
"#,
            ),
        ],
        &[(".viaThis()@src/child.ts", ".fetch()@src/base.ts")],
    );
}

#[test]
fn js_bare_call_does_not_link_to_imported_class_method() {
    check(
        &[
            (
                "src/base.js",
                r#"export class HttpBase {
  async fetch(url) { return url; }
}
"#,
            ),
            (
                "src/child.js",
                r#"import { HttpBase } from "./base.js";
export class Child extends HttpBase {
  async viaThis() { return this.fetch("/a"); }
  async viaGlobal() { return fetch("https://example.com"); }
}
"#,
            ),
        ],
        &[(".viaThis()@src/child.js", ".fetch()@src/base.js")],
    );
}

#[test]
fn ts_same_file_bare_call_does_not_link_to_class_method() {
    check(
        &[(
            "src/same.ts",
            r#"export abstract class HttpBase {
  async fetch(url: string): Promise<string> { return url; }
}
export class Child extends HttpBase {
  async viaThis() { return this.fetch("/a"); }
  async viaGlobal() { return fetch("https://example.com"); }
}
export async function helper() { return fetch("https://example.com"); }
"#,
        )],
        &[(".viaThis()@src/same.ts", ".fetch()@src/same.ts")],
    );
}

#[test]
fn ts_same_file_bare_call_resolves_to_free_function_not_class_method() {
    check(
        &[(
            "src/same.ts",
            r#"function helper(x: string): string { return x; }
export class Service {
  helper(x: string): string { return helper(x); }
}
"#,
        )],
        &[(".helper()@src/same.ts", "helper()@src/same.ts")],
    );
}

#[test]
fn ts_bare_call_still_resolves_to_imported_standalone_function_alongside_class_method() {
    check(
        &[
            (
                "src/base.ts",
                r#"export abstract class HttpBase {
  async fetch(url: string): Promise<string> { return url; }
}
export async function fetch(url: string): Promise<string> { return url; }
"#,
            ),
            (
                "src/child.ts",
                r#"import { HttpBase, fetch } from "./base";
export class Child extends HttpBase {
  async viaThis() { return this.fetch("/a"); }
  async viaImport() { return fetch("https://example.com"); }
}
"#,
            ),
        ],
        &[
            (".viaImport()@src/child.ts", "fetch()@src/base.ts"),
            (".viaThis()@src/child.ts", ".fetch()@src/base.ts"),
        ],
    );
}

#[test]
fn ts_bare_callback_ref_does_not_link_to_class_method() {
    let r = run(&[
        (
            "src/base.ts",
            r#"export class HttpBase {
  fetch(url: string) { return url; }
}
"#,
        ),
        (
            "src/child.ts",
            r#"import { HttpBase } from "./base";
export class Child extends HttpBase {
  register(run: (fn: unknown) => void) { run(fetch); }
}
"#,
        ),
    ]);
    assert!(pairs(&r, "indirect_call").is_empty());
}

/// A cached suffix (`.astro` reads its frontmatter as TypeScript) follows the
/// rule too, and the schema moved, so a cached result from before it is not
/// read.
#[test]
fn astro_frontmatter_follows_the_rule_and_the_cache_schema_moved() {
    const { assert!(graphicle::cache::AST_CACHE_SCHEMA >= 19) };
    let corpus = Corpus::new();
    let paths = write_all(
        &corpus,
        &[(
            "same.astro",
            "---\nexport class HttpBase {\n  fetch(url: string) { return url; }\n}\nexport function helper() { return fetch('/x'); }\n---\n<div></div>\n",
        )],
    );
    for _ in 0..2 {
        assert!(pairs(&corpus.extract(&paths), "calls").is_empty());
    }
}

/// An incremental run gives the graph of a full build.
#[test]
fn an_incremental_run_matches_a_full_build() {
    let base = "export class HttpBase {\n  async fetch(url: string) { return url; }\n}\n";
    let child = "import { HttpBase } from \"./base\";\nexport class Child extends HttpBase {\n  async viaThis() { return this.fetch(\"/a\"); }\n  async viaGlobal() { return fetch(\"/b\"); }\n}\n";
    let edited = format!("{child}// edited\n");
    let both = format!("{base}export async function fetch(url: string) {{ return url; }}\n");
    let importing = child.replace("{ HttpBase }", "{ HttpBase, fetch }");
    matches_full_build(
        &[("src/base.ts", base), ("src/child.ts", child)],
        &[
            &[("src/child.ts", Some(&edited))],
            &[
                ("src/base.ts", Some(&both)),
                ("src/child.ts", Some(&importing)),
            ],
            &[("src/child.ts", Some(&edited))],
            &[("src/child.ts", Some(&importing))],
        ],
    );
}
