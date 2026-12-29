//! Regression coverage for Rust module/import resolution and JSONC/tsconfig
//! path resolution in `graphicle_memory::structure`.
use graphicle_memory::structure::{REVISION, analyze, graph};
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

#[test]
fn inline_mod_tests_super_imports_stay_in_enclosing_module() {
    let raw = build(&[
        (
            "src/lib.rs",
            "mod a;\nmod b;\nmod other;\npub fn helper() {}\n#[cfg(test)]\nmod root_tests {\n    use super::super::nope;\n}\n",
        ),
        ("src/other.rs", "pub fn other_fn() {}\n"),
        (
            "src/a.rs",
            "pub fn helper() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    use super::helper;\n    use super::super::other::other_fn;\n    #[test]\n    fn t() { helper(); other_fn(); }\n}\n",
        ),
        (
            "src/b/mod.rs",
            "pub fn helper() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    use super::helper;\n    #[test]\n    fn t() { helper(); }\n}\n",
        ),
    ]);
    assert!(!imports(&raw, "src/a.rs", "src/lib.rs"));
    assert!(!imports(&raw, "src/b/mod.rs", "src/lib.rs"));
    assert!(imports(&raw, "src/a.rs", "src/other.rs"));
    assert_eq!(
        unresolved_import_reason(&raw, "src/lib.rs", "super::super::nope").as_deref(),
        Some("external_or_unresolved")
    );
}

#[test]
fn build_rs_resolves_sibling_mod_while_src_build_remains_submodule() {
    let raw = build(&[
        (
            "crates/x/build.rs",
            "mod gen;\npub fn helper() {}\nfn main() { gen::emit(); }\n",
        ),
        (
            "crates/x/gen.rs",
            "use super::helper;\npub fn emit() { helper(); }\n",
        ),
        ("crates/x/src/lib.rs", "mod build;\n"),
        (
            "crates/x/src/build.rs",
            "mod sub;\npub fn run() { sub::work(); }\n",
        ),
        ("crates/x/src/build/sub.rs", "pub fn work() {}\n"),
    ]);
    assert!(imports(&raw, "crates/x/build.rs", "crates/x/gen.rs"));
    assert!(imports(&raw, "crates/x/gen.rs", "crates/x/build.rs"));
    assert!(imports(
        &raw,
        "crates/x/src/build.rs",
        "crates/x/src/build/sub.rs"
    ));
}

#[test]
fn file_under_src_tests_inline_module_still_resolves_crate_imports() {
    let raw = build(&[
        ("src/lib.rs", "mod util;\nmod tests {\n    mod helper;\n}\n"),
        ("src/util.rs", "pub fn f() {}\n"),
        (
            "src/tests/helper.rs",
            "use crate::util::f;\npub fn run() { f(); }\n",
        ),
    ]);
    assert!(imports(&raw, "src/lib.rs", "src/tests/helper.rs"));
    assert!(imports(&raw, "src/tests/helper.rs", "src/util.rs"));
    assert_eq!(
        calls(&raw),
        vec![call("src/tests/helper.rs", "run", "src/util.rs", "f")]
    );
}

#[test]
fn module_named_src_still_finds_outer_crate_root() {
    let raw = build(&[
        ("src/lib.rs", "mod src;\nmod types;\n"),
        ("src/types.rs", "pub struct Span;\n"),
        ("src/src/lexer.rs", "use crate::types::Span;\n"),
    ]);
    assert!(imports(&raw, "src/src/lexer.rs", "src/types.rs"));
}

#[test]
fn structure_revision_reflects_updated_rust_analysis_output() {
    assert_eq!(REVISION, "graphicle-static-rust-8");
    let analyzed = analyze("src/lib.rs", "use crate::util::*;\n").unwrap();
    assert_eq!(analyzed["revision"], REVISION);
}

#[test]
fn nested_crate_under_top_level_src_resolves_build_script_and_integration_tests() {
    let raw = build(&[
        ("src/lib.rs", "pub fn outer_api() {}\n"),
        (
            "src/tools/foo/build.rs",
            "mod gen;\npub fn build_helper() {}\nfn main() { gen::emit(); }\n",
        ),
        (
            "src/tools/foo/gen.rs",
            "use super::build_helper;\npub fn emit() { build_helper(); }\n",
        ),
        (
            "src/tools/foo/src/lib.rs",
            "mod build;\npub fn foo_api() {}\nmod tests {\n    mod helper;\n}\n",
        ),
        (
            "src/tools/foo/src/build.rs",
            "mod sub;\npub fn run() { sub::work(); }\n",
        ),
        ("src/tools/foo/src/build/sub.rs", "pub fn work() {}\n"),
        (
            "src/tools/foo/src/tests/helper.rs",
            "use crate::foo_api;\npub fn check() { foo_api(); }\n",
        ),
        (
            "src/tools/foo/tests/it.rs",
            "mod common;\nfn run() { common::setup(); }\n",
        ),
        (
            "src/tools/foo/tests/common/mod.rs",
            "use crate::outer_api;\npub fn setup() {}\n",
        ),
        (
            "src/tools/bar/build.rs",
            "mod gen;\npub fn bar_helper() {}\nfn main() { gen::emit(); }\n",
        ),
        (
            "src/tools/bar/gen.rs",
            "use super::bar_helper;\npub fn emit() {}\n",
        ),
        ("src/tools/bar/tests/it.rs", "mod common;\n"),
        ("src/tools/bar/tests/common/mod.rs", "pub fn setup() {}\n"),
    ]);
    assert!(imports(
        &raw,
        "src/tools/foo/build.rs",
        "src/tools/foo/gen.rs"
    ));
    assert!(imports(
        &raw,
        "src/tools/foo/gen.rs",
        "src/tools/foo/build.rs"
    ));
    assert!(imports(
        &raw,
        "src/tools/foo/src/build.rs",
        "src/tools/foo/src/build/sub.rs"
    ));
    assert!(imports(
        &raw,
        "src/tools/foo/src/tests/helper.rs",
        "src/tools/foo/src/lib.rs"
    ));
    assert!(imports(
        &raw,
        "src/tools/foo/tests/it.rs",
        "src/tools/foo/tests/common/mod.rs"
    ));
    assert!(!imports(
        &raw,
        "src/tools/foo/tests/common/mod.rs",
        "src/tools/foo/build.rs"
    ));
    assert!(!imports(
        &raw,
        "src/tools/foo/tests/common/mod.rs",
        "src/lib.rs"
    ));
    assert_eq!(
        unresolved_import_reason(
            &raw,
            "src/tools/foo/tests/common/mod.rs",
            "crate::outer_api"
        )
        .as_deref(),
        Some("external_or_unresolved")
    );
    assert!(imports(
        &raw,
        "src/tools/bar/build.rs",
        "src/tools/bar/gen.rs"
    ));
    assert!(imports(
        &raw,
        "src/tools/bar/gen.rs",
        "src/tools/bar/build.rs"
    ));
    assert!(imports(
        &raw,
        "src/tools/bar/tests/it.rs",
        "src/tools/bar/tests/common/mod.rs"
    ));
}

#[test]
fn build_script_is_not_crate_root_for_files_outside_its_mod_tree() {
    let raw = build(&[
        ("src/lib.rs", "pub fn root_api() {}\n"),
        ("crates/x/build.rs", "fn main() {}\n"),
        ("crates/x/src/lib.rs", "pub fn api() {}\n"),
        ("crates/x/tests/other.rs", "pub fn other() {}\n"),
        (
            "crates/x/tests/it.rs",
            "mod common;\nfn helper() {}\nfn t() { common::setup(); }\n",
        ),
        (
            "crates/x/tests/common/mod.rs",
            "mod sub;\nuse crate::helper;\nuse super::other;\npub fn setup() { sub::step(); }\n",
        ),
        (
            "crates/x/tests/common/sub.rs",
            "use super::setup;\npub fn step() {}\n",
        ),
    ]);
    assert!(!imports(
        &raw,
        "crates/x/tests/common/mod.rs",
        "crates/x/build.rs"
    ));
    assert!(!imports(
        &raw,
        "crates/x/tests/common/mod.rs",
        "crates/x/tests/other.rs"
    ));
    assert!(!imports(&raw, "crates/x/tests/common/mod.rs", "src/lib.rs"));
    assert_eq!(
        unresolved_import_reason(&raw, "crates/x/tests/common/mod.rs", "crate::helper").as_deref(),
        Some("external_or_unresolved")
    );
    assert!(imports(
        &raw,
        "crates/x/tests/common/mod.rs",
        "crates/x/tests/common/sub.rs"
    ));
    assert!(imports(
        &raw,
        "crates/x/tests/common/sub.rs",
        "crates/x/tests/common/mod.rs"
    ));
}

#[test]
fn flat_crate_with_lib_and_build_rs_routes_build_modules_only_to_build_rs() {
    let raw = build(&[
        (
            "crates/flat/lib.rs",
            "mod app;\nmod shared;\npub fn h() {}\n",
        ),
        (
            "crates/flat/app.rs",
            "use super::h;\nuse crate::h as root_h;\npub fn run() { h(); root_h(); }\n",
        ),
        (
            "crates/flat/build.rs",
            "mod gen;\nmod shared;\npub fn h() {}\npub fn app() {}\nfn main() { gen::emit(); }\nmod tests {\n    use super::app;\n    fn check() { app(); }\n}\n",
        ),
        (
            "crates/flat/gen.rs",
            "mod nested;\nuse super::h;\nuse super::app;\nuse crate::h as build_h;\npub fn emit() { h(); app(); build_h(); nested::leaf(); }\n",
        ),
        (
            "crates/flat/gen/nested.rs",
            "use crate::h;\nuse super::super::h as top_h;\npub fn leaf() { h(); top_h(); }\n",
        ),
        ("crates/flat/shared.rs", "use crate::h;\n"),
    ]);
    assert!(imports(&raw, "crates/flat/app.rs", "crates/flat/lib.rs"));
    assert!(!imports(&raw, "crates/flat/app.rs", "crates/flat/build.rs"));
    assert!(imports(&raw, "crates/flat/gen.rs", "crates/flat/build.rs"));
    assert!(!imports(&raw, "crates/flat/gen.rs", "crates/flat/lib.rs"));
    assert!(!imports(&raw, "crates/flat/gen.rs", "crates/flat/app.rs"));
    assert!(!imports(&raw, "crates/flat/build.rs", "crates/flat/app.rs"));
    assert!(imports(
        &raw,
        "crates/flat/gen/nested.rs",
        "crates/flat/build.rs"
    ));
    assert!(!imports(
        &raw,
        "crates/flat/gen/nested.rs",
        "crates/flat/lib.rs"
    ));
    assert!(!imports(
        &raw,
        "crates/flat/shared.rs",
        "crates/flat/lib.rs"
    ));
    assert!(!imports(
        &raw,
        "crates/flat/shared.rs",
        "crates/flat/build.rs"
    ));
    assert_eq!(
        unresolved_import_reason(&raw, "crates/flat/shared.rs", "crate::h").as_deref(),
        Some("ambiguous")
    );
}

#[test]
fn flat_crate_modules_shared_by_lib_and_build_rs_are_ambiguous() {
    let raw = build(&[
        (
            "crates/flat/lib.rs",
            "mod a;\nmod b;\nmod app;\npub fn h() {}\n",
        ),
        (
            "crates/flat/build.rs",
            "mod a;\nmod b;\nmod gen;\npub fn h() {}\nfn main() {}\n",
        ),
        ("crates/flat/a.rs", "mod inner;\nuse super::h;\n"),
        ("crates/flat/a/inner.rs", "use crate::h;\n"),
        ("crates/flat/b.rs", "use crate::h;\n"),
        ("crates/flat/app.rs", "use super::h;\n"),
        ("crates/flat/gen.rs", "use super::h;\n"),
    ]);
    assert!(imports(&raw, "crates/flat/lib.rs", "crates/flat/a.rs"));
    assert!(imports(&raw, "crates/flat/build.rs", "crates/flat/a.rs"));
    assert!(imports(&raw, "crates/flat/a.rs", "crates/flat/a/inner.rs"));
    for (source, module) in [
        ("crates/flat/a.rs", "super::h"),
        ("crates/flat/a/inner.rs", "crate::h"),
        ("crates/flat/b.rs", "crate::h"),
    ] {
        assert_eq!(
            unresolved_import_reason(&raw, source, module).as_deref(),
            Some("ambiguous"),
            "{source} {module}"
        );
    }
    assert!(imports(&raw, "crates/flat/app.rs", "crates/flat/lib.rs"));
    assert!(!imports(&raw, "crates/flat/app.rs", "crates/flat/build.rs"));
    assert!(imports(&raw, "crates/flat/gen.rs", "crates/flat/build.rs"));
    assert!(!imports(&raw, "crates/flat/gen.rs", "crates/flat/lib.rs"));
}

#[test]
fn standalone_integration_test_inline_mod_does_not_link_to_sibling_test_target() {
    let raw = build(&[
        ("src/lib.rs", "pub fn app() {}\n"),
        ("tests/helper.rs", "pub fn helper() {}\n"),
        ("tests/common/mod.rs", "pub fn setup() {}\n"),
        ("tests/inner/child.rs", "pub fn child_fn() {}\n"),
        (
            "tests/integration.rs",
            "mod common;\nmod inner {\n    mod child;\n}\nfn helper() {}\nmod tests {\n    use super::helper;\n    use super::common::setup;\n    fn t() { helper(); setup(); }\n}\n",
        ),
        ("examples/other.rs", "pub fn other() {}\n"),
        (
            "examples/demo.rs",
            "fn other() {}\nmod tests {\n    use super::other;\n    fn t() { other(); }\n}\n",
        ),
    ]);
    assert!(!imports(&raw, "tests/integration.rs", "tests/helper.rs"));
    assert!(imports(&raw, "tests/integration.rs", "tests/common/mod.rs"));
    assert!(imports(
        &raw,
        "tests/integration.rs",
        "tests/inner/child.rs"
    ));
    assert!(!imports(&raw, "examples/demo.rs", "examples/other.rs"));
    assert_eq!(
        calls(&raw),
        vec![
            call("examples/demo.rs", "t", "examples/demo.rs", "other"),
            call("tests/integration.rs", "t", "tests/common/mod.rs", "setup"),
            call(
                "tests/integration.rs",
                "t",
                "tests/integration.rs",
                "helper"
            ),
        ]
    );
}

#[test]
fn submodule_named_build_inside_src_subdir_is_not_treated_as_package_root() {
    let raw = build(&[
        ("crates/x/src/lib.rs", "mod sub;\npub fn api() {}\n"),
        ("crates/x/src/sub.rs", "mod build;\n"),
        (
            "crates/x/src/sub/build.rs",
            "mod leaf;\npub fn run() { leaf::work(); }\n",
        ),
        (
            "crates/x/src/sub/build/leaf.rs",
            "use crate::api;\npub fn work() { api(); }\n",
        ),
    ]);
    assert!(imports(
        &raw,
        "crates/x/src/sub/build.rs",
        "crates/x/src/sub/build/leaf.rs"
    ));
    assert!(imports(
        &raw,
        "crates/x/src/sub/build/leaf.rs",
        "crates/x/src/lib.rs"
    ));
}

#[test]
fn inline_declared_module_folder_holding_build_rs_is_not_a_package() {
    let raw = build(&[
        (
            "crates/x/src/lib.rs",
            "pub mod gen {\n    pub mod build;\n    pub mod other;\n}\npub fn api() {}\n",
        ),
        (
            "crates/x/src/gen/build.rs",
            "use crate::api;\npub fn b() {}\n",
        ),
        (
            "crates/x/src/gen/other.rs",
            "use crate::api;\npub fn o() {}\n",
        ),
    ]);
    assert!(imports(
        &raw,
        "crates/x/src/lib.rs",
        "crates/x/src/gen/build.rs"
    ));
    assert!(imports(
        &raw,
        "crates/x/src/gen/build.rs",
        "crates/x/src/lib.rs"
    ));
    assert!(imports(
        &raw,
        "crates/x/src/gen/other.rs",
        "crates/x/src/lib.rs"
    ));
    assert_eq!(
        unresolved_import_reason(&raw, "crates/x/src/gen/other.rs", "crate::api").as_deref(),
        None
    );
}

#[test]
fn module_folder_holding_main_rs_is_not_a_crate_boundary() {
    let declared_by_file = build(&[
        ("src/lib.rs", "pub mod cli;\n"),
        (
            "src/cli/mod.rs",
            "pub mod main;\nmod tests {\n    mod a;\n    mod b;\n}\n",
        ),
        ("src/cli/main.rs", "pub fn run() {}\n"),
        ("src/cli/tests/a.rs", "use super::b::check;\n"),
        ("src/cli/tests/b.rs", "pub fn check() {}\n"),
    ]);
    assert!(imports(
        &declared_by_file,
        "src/cli/mod.rs",
        "src/cli/tests/a.rs"
    ));
    assert!(imports(
        &declared_by_file,
        "src/cli/tests/a.rs",
        "src/cli/tests/b.rs"
    ));
    let declared_inline = build(&[
        (
            "src/lib.rs",
            "pub mod cli {\n    pub mod main;\n    mod tests {\n        mod a;\n        mod b;\n    }\n}\n",
        ),
        ("src/cli/main.rs", "pub fn run() {}\n"),
        ("src/cli/tests/a.rs", "use super::b::check;\n"),
        ("src/cli/tests/b.rs", "pub fn check() {}\n"),
    ]);
    assert!(imports(
        &declared_inline,
        "src/lib.rs",
        "src/cli/tests/a.rs"
    ));
    assert!(imports(
        &declared_inline,
        "src/cli/tests/a.rs",
        "src/cli/tests/b.rs"
    ));
}

#[test]
fn build_rs_beside_a_lib_rs_that_declares_mod_build_stays_a_build_script() {
    let raw = build(&[
        ("crates/x/lib.rs", "mod build;\npub fn api() {}\n"),
        ("crates/x/build.rs", "mod codegen;\nfn main() {}\n"),
        ("crates/x/codegen.rs", "pub fn g() {}\n"),
    ]);
    assert!(imports(&raw, "crates/x/build.rs", "crates/x/codegen.rs"));
}

#[test]
fn module_named_main_rs_does_not_make_files_beside_it_modules() {
    let raw = build(&[
        ("src/lib.rs", "pub mod cli;\n"),
        ("src/cli/mod.rs", "pub mod main;\n"),
        ("src/cli/main.rs", "mod sub {\n    mod build;\n}\n"),
        ("src/cli/sub/build.rs", "mod gen;\nfn main() {}\n"),
        ("src/cli/sub/gen.rs", "pub fn g() {}\n"),
    ]);
    assert!(imports(&raw, "src/cli/sub/build.rs", "src/cli/sub/gen.rs"));
}

#[test]
fn lib_rs_declared_by_main_rs_beside_it_keeps_its_own_module_tree() {
    let raw = build(&[
        ("src/main.rs", "mod lib;\nfn main() {}\n"),
        (
            "src/lib.rs",
            "pub mod gen {\n    pub mod build;\n    pub mod other;\n}\n",
        ),
        ("src/gen/build.rs", "use super::other::f;\n"),
        ("src/gen/other.rs", "pub fn f() {}\n"),
    ]);
    assert!(imports(&raw, "src/gen/build.rs", "src/gen/other.rs"));
}

/// The limit is on the module a `use` names, not on the names it brings in:
/// a long group still gives its import. A module path over the limit is
/// left out, and an issue says so.
#[test]
fn a_long_use_keeps_its_module_and_a_long_path_is_reported() {
    let names: Vec<String> = (0..400).map(|i| format!("name_{i}")).collect();
    let group = format!("use crate::util::{{{}}};\n", names.join(", "));
    assert!(group.len() > 2_000);
    let raw = build(&[
        ("src/lib.rs", "mod util;\nmod sub;\n"),
        ("src/util.rs", "pub fn name_0() {}\n"),
        ("src/sub.rs", &group),
    ]);
    assert!(imports(&raw, "src/sub.rs", "src/util.rs"));
    let issues = |text: &str| analyze("src/sub.rs", text).unwrap()["issues"].to_string();
    assert!(issues(&group).contains("Rust grouped/glob use at line 1"));

    let path = format!("use {}::name;\n", vec!["part"; 400].join("::"));
    let found = issues(&path);
    assert!(
        found.contains("Rust use at line 1 names a path over 2,000 bytes and was left out"),
        "{found}"
    );
}
