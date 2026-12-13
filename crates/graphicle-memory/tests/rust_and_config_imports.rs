//! Regression coverage for Rust module/import resolution and JSONC/tsconfig
//! path resolution in `graphicle_memory::structure`.
use graphicle_memory::structure::{analyze, graph};
use serde_json::{Map, Value};

fn build(files: &[(&str, &str)]) -> Value {
    let mut analyses = Map::new();
    for (path, content) in files {
        analyses.insert((*path).to_string(), analyze(path, content).unwrap());
    }
    graph(&Value::Object(analyses)).unwrap()
}

fn imports(raw: &Value, source: &str, target: &str) -> bool {
    raw["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "imports" && e["source"] == source && e["target"] == target)
}

fn calls(raw: &Value) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = raw["symbol_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            ["path", "caller", "callee_path", "callee"]
                .iter()
                .map(|k| r[k].as_str().unwrap().to_string())
                .collect()
        })
        .collect();
    out.sort();
    out
}

fn call(a: &str, b: &str, c: &str, d: &str) -> Vec<String> {
    vec![a.into(), b.into(), c.into(), d.into()]
}

fn unresolved_import_reason(raw: &Value, source: &str, module: &str) -> Option<String> {
    raw["unresolved"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["source"] == source && u["module"] == module)
        .and_then(|u| u["reason"].as_str())
        .map(str::to_owned)
}

#[test]
fn workspace_crate_imports_resolve_within_member_src_root() {
    let raw = build(&[
        (
            "crates/app/src/lib.rs",
            "mod util;\nmod sub;\npub fn root_helper() {}\n",
        ),
        ("crates/app/src/util.rs", "pub fn format_name() {}\n"),
        ("crates/other/src/util.rs", "pub fn format_name() {}\n"),
        (
            "crates/app/src/sub.rs",
            "use crate::util::format_name;\nuse crate::root_helper;\n\npub fn run() {\n    format_name();\n    root_helper();\n}\n",
        ),
    ]);
    assert!(imports(
        &raw,
        "crates/app/src/sub.rs",
        "crates/app/src/util.rs"
    ));
    assert!(imports(
        &raw,
        "crates/app/src/sub.rs",
        "crates/app/src/lib.rs"
    ));
    assert!(!imports(
        &raw,
        "crates/app/src/sub.rs",
        "crates/other/src/util.rs"
    ));
    assert_eq!(
        calls(&raw),
        vec![
            call(
                "crates/app/src/sub.rs",
                "run",
                "crates/app/src/lib.rs",
                "root_helper"
            ),
            call(
                "crates/app/src/sub.rs",
                "run",
                "crates/app/src/util.rs",
                "format_name"
            ),
        ]
    );
}

#[test]
fn super_and_self_relative_imports_follow_rust_module_hierarchy() {
    let raw = build(&[
        ("src/lib.rs", "mod util;\nmod sub;\npub fn root_fn() {}\n"),
        ("src/util.rs", "pub fn util_fn() {}\n"),
        (
            "src/sub.rs",
            "mod child;\nmod sibling;\npub fn parent_fn() {}\n",
        ),
        ("src/sub/sibling.rs", "pub fn sib_fn() {}\n"),
        ("src/sub/child/leaf.rs", "pub fn leaf_fn() {}\n"),
        (
            "src/sub/child.rs",
            "mod leaf;\nuse super::parent_fn;\nuse super::sibling::sib_fn;\nuse super::super::util::util_fn;\nuse super::super::root_fn;\nuse self::leaf::leaf_fn;\n\npub fn run() {\n    parent_fn();\n    sib_fn();\n    util_fn();\n    root_fn();\n    leaf_fn();\n}\n",
        ),
    ]);
    assert!(imports(&raw, "src/sub/child.rs", "src/sub.rs"));
    assert!(imports(&raw, "src/sub/child.rs", "src/sub/sibling.rs"));
    assert!(imports(&raw, "src/sub/child.rs", "src/util.rs"));
    assert!(imports(&raw, "src/sub/child.rs", "src/lib.rs"));
    assert!(imports(&raw, "src/sub/child.rs", "src/sub/child/leaf.rs"));
    assert_eq!(
        calls(&raw),
        vec![
            call("src/sub/child.rs", "run", "src/lib.rs", "root_fn"),
            call("src/sub/child.rs", "run", "src/sub.rs", "parent_fn"),
            call(
                "src/sub/child.rs",
                "run",
                "src/sub/child/leaf.rs",
                "leaf_fn"
            ),
            call("src/sub/child.rs", "run", "src/sub/sibling.rs", "sib_fn"),
            call("src/sub/child.rs", "run", "src/util.rs", "util_fn"),
        ]
    );
}

#[test]
fn mod_rs_directory_module_resolves_super_and_self() {
    let raw = build(&[
        ("src/lib.rs", "mod util;\nmod sub;\n"),
        ("src/util.rs", "pub fn util_fn() {}\n"),
        ("src/sub/nested.rs", "pub fn nested_fn() {}\n"),
        (
            "src/sub/mod.rs",
            "mod nested;\nuse super::util::util_fn;\nuse self::nested::nested_fn;\n\npub fn run() {\n    util_fn();\n    nested_fn();\n}\n",
        ),
    ]);
    assert!(imports(&raw, "src/sub/mod.rs", "src/util.rs"));
    assert!(imports(&raw, "src/sub/mod.rs", "src/sub/nested.rs"));
    assert_eq!(
        calls(&raw),
        vec![
            call("src/sub/mod.rs", "run", "src/sub/nested.rs", "nested_fn"),
            call("src/sub/mod.rs", "run", "src/util.rs", "util_fn"),
        ]
    );
}

#[test]
fn rust_2018_submodule_mod_declaration_resolves_under_module_directory() {
    let raw = build(&[
        ("src/lib.rs", "mod sub;\nmod child;\n"),
        ("src/child.rs", "pub fn work() {}\n"),
        ("src/sub/child.rs", "pub fn work() {}\n"),
        (
            "src/sub.rs",
            "mod child;\n\npub fn run() {\n    child::work();\n}\n",
        ),
    ]);
    assert!(imports(&raw, "src/sub.rs", "src/sub/child.rs"));
    assert!(!imports(&raw, "src/sub.rs", "src/child.rs"));
    assert_eq!(
        calls(&raw),
        vec![call("src/sub.rs", "run", "src/sub/child.rs", "work")]
    );
}

#[test]
fn super_cannot_escape_crate_root_and_leading_colons_stay_external() {
    let raw = build(&[
        ("crates/other/src/lib.rs", "pub fn external_fn() {}\n"),
        ("crates/app/src/util.rs", "pub fn local_fn() {}\n"),
        (
            "crates/app/src/lib.rs",
            "mod sub;\nuse super::other;\nuse ::util::local_fn;\n",
        ),
        (
            "crates/app/src/sub.rs",
            "use super::super::other;\nuse ::util::local_fn;\n",
        ),
    ]);
    assert!(!imports(
        &raw,
        "crates/app/src/lib.rs",
        "crates/app/src/util.rs"
    ));
    assert!(!imports(
        &raw,
        "crates/app/src/sub.rs",
        "crates/app/src/util.rs"
    ));
    assert_eq!(
        unresolved_import_reason(&raw, "crates/app/src/lib.rs", "super::other").as_deref(),
        Some("external_or_unresolved")
    );
    assert_eq!(
        unresolved_import_reason(&raw, "crates/app/src/sub.rs", "super::super::other").as_deref(),
        Some("external_or_unresolved")
    );
    assert_eq!(
        unresolved_import_reason(&raw, "crates/app/src/sub.rs", "::util::local_fn").as_deref(),
        Some("external_or_unresolved")
    );
}

#[test]
fn dual_lib_and_main_crate_disambiguates_by_mod_declaration_and_refuses_ambiguity() {
    let raw = build(&[
        ("src/lib.rs", "pub mod lib_mod;\npub fn lib_fn() {}\n"),
        ("src/main.rs", "mod bin_mod;\nfn bin_fn() {}\n"),
        (
            "src/lib_mod.rs",
            "use crate::lib_fn;\npub fn run_lib() { lib_fn(); }\n",
        ),
        (
            "src/bin_mod.rs",
            "use crate::bin_fn;\npub fn run_bin() { bin_fn(); }\n",
        ),
        ("src/orphan.rs", "use crate::lib_fn;\n"),
    ]);
    assert!(imports(&raw, "src/lib_mod.rs", "src/lib.rs"));
    assert!(!imports(&raw, "src/lib_mod.rs", "src/main.rs"));
    assert!(imports(&raw, "src/bin_mod.rs", "src/main.rs"));
    assert!(!imports(&raw, "src/bin_mod.rs", "src/lib.rs"));
    assert!(!imports(&raw, "src/orphan.rs", "src/lib.rs"));
    assert!(!imports(&raw, "src/orphan.rs", "src/main.rs"));
    assert_eq!(
        unresolved_import_reason(&raw, "src/orphan.rs", "crate::lib_fn").as_deref(),
        Some("ambiguous")
    );
    assert_eq!(
        calls(&raw),
        vec![
            call("src/bin_mod.rs", "run_bin", "src/main.rs", "bin_fn"),
            call("src/lib_mod.rs", "run_lib", "src/lib.rs", "lib_fn"),
        ]
    );
}

#[test]
fn rust_glob_and_grouped_use_preserve_module_navigation() {
    let raw = build(&[
        ("src/lib.rs", "mod util;\nmod sub;\npub fn root_fn() {}\n"),
        ("src/util.rs", "pub fn helper() {}\n"),
        ("src/sub.rs", "mod child;\npub fn parent_fn() {}\n"),
        (
            "src/sub/child.rs",
            "use crate::util::*;\nuse super::{parent_fn};\nuse crate::{root_fn};\n",
        ),
    ]);
    assert!(imports(&raw, "src/sub/child.rs", "src/util.rs"));
    assert!(imports(&raw, "src/sub/child.rs", "src/sub.rs"));
    assert!(imports(&raw, "src/sub/child.rs", "src/lib.rs"));
    assert!(calls(&raw).is_empty());
}

#[test]
fn standalone_integration_test_resolves_local_mod_helper() {
    let raw = build(&[
        ("src/lib.rs", "pub fn app() {}\n"),
        ("tests/common/mod.rs", "pub fn setup() {}\n"),
        (
            "tests/api.rs",
            "mod common;\n\nfn check() {\n    common::setup();\n}\n",
        ),
    ]);
    assert!(imports(&raw, "tests/api.rs", "tests/common/mod.rs"));
    assert_eq!(
        calls(&raw),
        vec![call(
            "tests/api.rs",
            "check",
            "tests/common/mod.rs",
            "setup"
        )]
    );
}

#[test]
fn jsonc_rejects_unterminated_block_comment_at_eof_and_accepts_utf8_bom() {
    let broken = analyze(
        "tsconfig.json",
        "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"src/*\"]}}}/*",
    )
    .unwrap();
    assert!(
        broken.get("module_configuration").is_none(),
        "unterminated trailing /* must not produce module_configuration: {broken}"
    );

    let raw = build(&[
        (
            "tsconfig.json",
            "\u{feff}{\"compilerOptions\":{\"paths\":{\"@/*\":[\"custom/*\"]}}}",
        ),
        ("custom/util.ts", "export function greet() {}\n"),
        (
            "src/app.ts",
            "import { greet } from '@/util';\nexport function run() { greet(); }\n",
        ),
    ]);
    assert_eq!(
        calls(&raw),
        vec![call("src/app.ts", "run", "custom/util.ts", "greet")]
    );
}

#[test]
fn tsconfig_takes_precedence_over_sibling_jsconfig_and_normalizes_wildcard_paths() {
    let raw = build(&[
        (
            "tsconfig.json",
            "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"ts_dir/*\"]}}}",
        ),
        (
            "jsconfig.json",
            "{\"compilerOptions\":{\"paths\":{\"@/*\":[\"js_dir/*\"]}}}",
        ),
        ("ts_dir/util.ts", "export function helper() {}\n"),
        ("js_dir/util.ts", "export function helper() {}\n"),
        (
            "src/app.ts",
            "import { helper } from '@/nested/../util';\nimport { gone } from '@/../../outside';\nexport function run() { helper(); gone(); }\n",
        ),
    ]);
    assert!(imports(&raw, "src/app.ts", "ts_dir/util.ts"));
    assert!(!imports(&raw, "src/app.ts", "js_dir/util.ts"));
    assert_eq!(
        calls(&raw),
        vec![call("src/app.ts", "run", "ts_dir/util.ts", "helper")]
    );
    assert_eq!(
        unresolved_import_reason(&raw, "src/app.ts", "@/../../outside").as_deref(),
        Some("external_or_unresolved")
    );
}
