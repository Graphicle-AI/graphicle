// Adapted from Graphify 0.9.123 (732a3aed, #5590), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_ts_typed_template_and_annotation.py
//! Generic tagged templates (`` sql<T>`...` ``): the type arguments the
//! grammar confirms are blanked in place for extraction and named-import
//! resolution, so aliased tags keep their calls.
use graphicle::api::{ExtractOptions, extract};
use graphicle::extract_languages::{extract_language, normalize_ts_tag_and_import_annotations};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

fn tmp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn base_name(v: &Value) -> String {
    let file = v.as_str().unwrap_or("");
    file.rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

#[test]
fn generic_tagged_templates_resolve_import_alias_and_interpolation() {
    for suffix in [".ts", ".tsx"] {
        let (_dir, root) = tmp();
        let tag = root.join("query.ts");
        fs::write(
            &tag,
            "export function tag<T>(parts: TemplateStringsArray, ...args: unknown[]): T { throw 0; }\n",
        )
        .unwrap();
        let name = format!("input{suffix}");
        let caller = root.join(&name);
        let mut source = "import { tag as sql } from './query';\n\
                          function parameter() { return 42; }\n\
                          export function simple() { return sql<number>`count`; }\n\
                          export function union() { return sql<string | null>`name`; }\n\
                          export function nested() {\n\
                          \x20 return sql<\n\
                          \x20   ReadonlyArray<Promise<number>>\n\
                          \x20 > `select ${parameter()}`;\n\
                          }\n\
                          export function untyped() { return sql`select`; }\n"
            .to_string();
        if suffix == ".tsx" {
            source.push_str("export function component() { return <div />; }\n");
        }
        fs::write(&caller, source).unwrap();
        let result = extract(
            &[tag, caller],
            &ExtractOptions {
                root: Some(root.clone()),
                cache_root: Some(root.join("cache")),
                parallel: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            result["failed_sources"]
                .as_array()
                .is_none_or(|f| f.is_empty()),
            "{}",
            result["failed_sources"]
        );
        let nodes = result["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| (n["id"].as_str().unwrap().to_string(), n))
            .collect::<BTreeMap<_, _>>();
        let label = |id: &Value| {
            nodes[id.as_str().unwrap()]["label"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let calls = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["relation"] == "calls")
            .map(|e| {
                (
                    label(&e["source"]),
                    label(&e["target"]),
                    base_name(&e["source_file"]),
                    e["source_location"].as_str().unwrap_or("").to_string(),
                    base_name(&nodes[e["target"].as_str().unwrap()]["source_file"]),
                )
            })
            .collect::<BTreeSet<_>>();
        let row = |a: &str, b: &str, c: &str, d: &str, e: &str| {
            (
                a.to_string(),
                b.to_string(),
                c.to_string(),
                d.to_string(),
                e.to_string(),
            )
        };
        assert_eq!(
            calls,
            BTreeSet::from([
                row("simple()", "tag()", &name, "L3", "query.ts"),
                row("union()", "tag()", &name, "L4", "query.ts"),
                row("nested()", "tag()", &name, "L6", "query.ts"),
                row("nested()", "parameter()", &name, "L8", &name),
                row("untyped()", "tag()", &name, "L10", "query.ts"),
            ]),
            "{suffix}"
        );
    }
}

#[test]
fn generic_tagged_templates_recover_after_misparsed_opening() {
    let (_dir, root) = tmp();
    let path = root.join("input.ts");
    fs::write(
        &path,
        "export function load(flag: boolean) {\n\
         \x20 return select({ value: flag\n\
         \x20   ? sql<unknown>`null`\n\
         \x20   : sql<unknown>`(\n\
         \x20       select ${parameter()}\n\
         \x20     )`,\n\
         \x20 });\n\
         }\n\
         export function later() {}\n",
    )
    .unwrap();
    let result = extract_language(&path, "JS");
    assert!(
        result.get("parse_errors").is_none_or(Value::is_null),
        "{}",
        result["parse_errors"]
    );
    let labels = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["label"].as_str().unwrap_or("").to_string())
        .collect::<BTreeSet<_>>();
    assert!(
        labels.contains("load()") && labels.contains("later()"),
        "{labels:?}"
    );
    let calls = result["raw_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["callee"].as_str().unwrap_or("").to_string(),
                c["source_location"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect::<BTreeSet<_>>();
    let expected = [
        ("select", "L2"),
        ("sql", "L3"),
        ("sql", "L4"),
        ("parameter", "L5"),
    ]
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .into_iter()
    .collect::<BTreeSet<_>>();
    assert_eq!(calls, expected);
}

#[test]
fn generic_tagged_template_repair_leaves_other_source_unchanged() {
    let source: &[u8] = b"// sql<number>`comment`\n\
        /* sql<string | null>`block comment` */\n\
        const literal = \"sql<number>`string`\";\n\
        const template = `sql<number>`;\n\
        const compared = (a < b) > `runtime`;\n\
        const updated = a++<b>`runtime`;\n\
        const count = sql<number>`select`;\n";
    let expected = String::from_utf8_lossy(source)
        .replace("<number>`select`", "        `select`")
        .into_bytes();
    assert_eq!(
        normalize_ts_tag_and_import_annotations(source, false).map(String::from_utf8),
        Some(Ok(String::from_utf8(expected).unwrap()))
    );
}
