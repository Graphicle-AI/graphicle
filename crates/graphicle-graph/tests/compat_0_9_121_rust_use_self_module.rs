// Adapted from Graphify 0.9.121, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_rust_use_self_module.py
//! Rust module-path imports, plain and grouped (`a::dev::{self}`), land on
//! the module's file, following only modules each parent file declares
//! (Graphify 0.9.121, #5398: 3be6d834, 626fb1b5, bb787f2a, df99a8fe,
//! 1383687c, ae8c26df, 2f6e4b6b, 178938ab, 5db50ae7).
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

struct Fixture {
    _dir: tempfile::TempDir,
    _cache: tempfile::TempDir,
    root: std::path::PathBuf,
    result: Value,
}

fn extract_fixture(files: &[(&str, &str)], cargo_toml: Option<&str>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    if let Some(cargo) = cargo_toml {
        fs::write(root.join("Cargo.toml"), cargo).unwrap();
    }
    for (relative, body) in files {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
    }
    let mut paths = files
        .iter()
        .filter(|(relative, _)| relative.ends_with(".rs"))
        .map(|(relative, _)| root.join(relative))
        .collect::<Vec<_>>();
    paths.sort();
    let result = extract(
        &paths,
        &ExtractOptions {
            root: Some(root.clone()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap();
    Fixture {
        _dir: dir,
        _cache: cache,
        root,
        result,
    }
}

fn node_id(result: &Value, suffix: &str) -> String {
    let name = Path::new(suffix).file_name().unwrap().to_str().unwrap();
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["source_file"].as_str().unwrap_or("").ends_with(suffix) && n["label"] == name)
        .unwrap_or_else(|| panic!("no file node for {suffix}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn import_targets(result: &Value, source: &str, line: usize) -> Vec<String> {
    let location = format!("L{line}");
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["source"] == source
                && e["relation"] == "imports_from"
                && e["source_location"] == location
        })
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

fn assert_no_dangling_extraction_edges(result: &Value) {
    let ids = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    let dangling = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            !ids.contains(e["source"].as_str().unwrap())
                || !ids.contains(e["target"].as_str().unwrap())
        })
        .collect::<Vec<_>>();
    assert!(dangling.is_empty(), "{dangling:?}");
}

/// `_build_graph` + `_assert_no_dev_concept`: a full code build of the
/// fixture has no `dev` concept node.
fn assert_no_dev_concept_in_build(root: &Path) {
    let args = [
        "extract",
        root.to_str().unwrap(),
        "--code-only",
        "--no-cluster",
    ]
    .map(String::from);
    let out = graphicle::cli::run(&args);
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    let graph: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".graphicle/graph.json")).unwrap())
            .unwrap();
    assert!(
        !graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "dev" && n["type"] == "concept")
    );
}

fn check_resolved(f: &Fixture, source: &str, module: &str, line: usize) {
    let source = node_id(&f.result, source);
    let module = node_id(&f.result, module);
    assert!(
        import_targets(&f.result, &source, line).contains(&module),
        "{:?}",
        import_targets(&f.result, &source, line)
    );
    assert_no_dangling_extraction_edges(&f.result);
    assert_no_dev_concept_in_build(&f.root);
}

const BABA_CARGO: &str =
    "[package]\nname = \"baba-actions\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const MYAPP_CARGO: &str = "[package]\nname = \"myapp\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

#[test]
fn regression_no_manifest_declared_module_resolves_structurally() {
    let f = extract_fixture(
        &[
            ("actions/src/lib.rs", "pub mod dev;\n"),
            ("actions/src/dev.rs", "pub struct Runner;\n"),
            (
                "actions/src/bin/b.rs",
                "use baba_actions::dev::{self, Runner};\nfn run(_runner: Runner) {}\n",
            ),
        ],
        None,
    );
    check_resolved(&f, "actions/src/bin/b.rs", "actions/src/dev.rs", 1);
}

#[test]
fn coverage_no_manifest_undeclared_module_file_is_not_linked() {
    let f = extract_fixture(
        &[
            ("actions/src/lib.rs", "pub mod ports;\n"),
            ("actions/src/dev.rs", "pub struct Runner;\n"),
            ("actions/src/bin/b.rs", "use baba_actions::dev::{self};\n"),
        ],
        None,
    );
    let source = node_id(&f.result, "actions/src/bin/b.rs");
    let module = node_id(&f.result, "actions/src/dev.rs");
    let targets = import_targets(&f.result, &source, 1);
    assert!(targets.contains(&"dev".to_string()), "{targets:?}");
    assert!(!targets.contains(&module));
}

#[test]
fn regression_cargo_package_name_with_hyphen_resolves_self_module() {
    let f = extract_fixture(
        &[
            ("src/lib.rs", "pub mod dev;\n"),
            ("src/dev.rs", "pub struct Runner;\n"),
            (
                "src/bin/main.rs",
                "use baba_actions::dev::{self, Runner};\nfn run(_runner: Runner) {}\n",
            ),
        ],
        Some(BABA_CARGO),
    );
    check_resolved(&f, "src/bin/main.rs", "src/dev.rs", 1);
}

#[test]
fn coverage_external_serde_self_does_not_bind_local_declared_de() {
    let f = extract_fixture(
        &[
            ("src/lib.rs", "pub mod de;\n"),
            ("src/de.rs", "pub struct LocalDecoder;\n"),
            ("src/main.rs", "use serde::de::{self, Visitor};\n"),
        ],
        Some(MYAPP_CARGO),
    );
    let source = node_id(&f.result, "src/main.rs");
    let local_de = node_id(&f.result, "src/de.rs");
    let targets = import_targets(&f.result, &source, 1);
    assert!(targets.contains(&"de".to_string()), "{targets:?}");
    assert!(!targets.contains(&local_de));
}

#[test]
fn coverage_unrelated_crates_are_not_guessed() {
    let f = extract_fixture(
        &[
            (
                "crate_a/Cargo.toml",
                "[package]\nname = \"crate-a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("crate_a/src/lib.rs", "pub mod dev;\n"),
            ("crate_a/src/dev.rs", "pub struct A;\n"),
            (
                "crate_b/Cargo.toml",
                "[package]\nname = \"crate-b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("crate_b/src/lib.rs", "pub mod dev;\n"),
            ("crate_b/src/dev.rs", "pub struct B;\n"),
            ("consumer/src/lib.rs", "pub fn consumer() {}\n"),
            ("consumer/src/main.rs", "use baba_actions::dev::{self};\n"),
        ],
        None,
    );
    let source = node_id(&f.result, "consumer/src/main.rs");
    let local = [
        node_id(&f.result, "crate_a/src/dev.rs"),
        node_id(&f.result, "crate_b/src/dev.rs"),
    ];
    let targets = import_targets(&f.result, &source, 1);
    assert!(targets.contains(&"dev".to_string()), "{targets:?}");
    assert!(!local.iter().any(|m| targets.contains(m)));
}

#[test]
fn regression_self_as_alias_targets_original_module_file() {
    let f = extract_fixture(
        &[
            (
                "src/lib.rs",
                "pub mod dev;\nuse crate::dev::{self as runtime};\n",
            ),
            ("src/dev.rs", "pub struct Runner;\n"),
        ],
        None,
    );
    check_resolved(&f, "src/lib.rs", "src/dev.rs", 2);
}

#[test]
fn regression_crate_and_super_self_groups_target_module_file() {
    let f = extract_fixture(
        &[
            (
                "src/lib.rs",
                "pub mod dev;\npub mod nested;\nuse crate::dev::{self};\n",
            ),
            ("src/dev.rs", "pub struct Runner;\n"),
            ("src/nested.rs", "use super::dev::{self};\n"),
        ],
        None,
    );
    let module = node_id(&f.result, "src/dev.rs");
    let nested = node_id(&f.result, "src/nested.rs");
    assert!(import_targets(&f.result, &nested, 1).contains(&module));
    check_resolved(&f, "src/lib.rs", "src/dev.rs", 3);
}

#[test]
fn regression_cargo_self_group_resolves_dev_mod_rs() {
    let f = extract_fixture(
        &[
            ("src/lib.rs", "pub mod dev;\n"),
            ("src/dev/mod.rs", "pub struct Runner;\n"),
            (
                "src/bin/main.rs",
                "use baba_actions::dev::{self, Runner};\nfn run(_runner: Runner) {}\n",
            ),
        ],
        Some(BABA_CARGO),
    );
    check_resolved(&f, "src/bin/main.rs", "src/dev/mod.rs", 1);
}

#[test]
fn regression_nested_cargo_path_does_not_match_other_dev_file() {
    let f = extract_fixture(
        &[
            ("src/lib.rs", "pub mod a;\nuse crate::a::dev::{self};\n"),
            ("src/a.rs", "pub mod dev;\n"),
            ("src/other/dev.rs", "pub struct WrongModule;\n"),
        ],
        Some(MYAPP_CARGO),
    );
    let source = node_id(&f.result, "src/lib.rs");
    let other_dev = node_id(&f.result, "src/other/dev.rs");
    let targets = import_targets(&f.result, &source, 2);
    assert!(targets.contains(&"dev".to_string()), "{targets:?}");
    assert!(!targets.contains(&other_dev));
}

#[test]
fn regression_nested_cargo_path_resolves_declared_module_file() {
    let f = extract_fixture(
        &[
            ("src/lib.rs", "pub mod a;\nuse crate::a::dev::{self};\n"),
            ("src/a.rs", "pub mod dev;\n"),
            ("src/a/dev.rs", "pub struct Runner;\n"),
        ],
        Some(MYAPP_CARGO),
    );
    check_resolved(&f, "src/lib.rs", "src/a/dev.rs", 2);
}

#[test]
fn regression_issue_four_file_reproduction_and_sibling_imports() {
    let f = extract_fixture(
        &[
            (
                "actions/src/lib.rs",
                "pub mod dev;\npub mod ports;\npub use ports::Intent;\n",
            ),
            (
                "actions/src/dev.rs",
                "pub struct SystemRunner;\npub fn build() {}\n",
            ),
            (
                "actions/src/ports.rs",
                "pub trait Console {\n    fn out(&self, line: &str);\n}\npub struct SystemConsole;\npub struct Intent;\n",
            ),
            (
                "actions/src/bin/b.rs",
                "use baba_actions::Intent;\nuse baba_actions::dev::{self, SystemRunner};\nuse baba_actions::ports::{Console, SystemConsole};\n\nfn run(c: &dyn Console, _i: &Intent, _s: SystemConsole, _r: SystemRunner) {\n    c.out(\"hi\");\n    dev::build();\n}\n\nfn main() {}\n",
            ),
        ],
        None,
    );
    let source = node_id(&f.result, "actions/src/bin/b.rs");
    let targets = (1..=3)
        .flat_map(|line| import_targets(&f.result, &source, line))
        .collect::<BTreeSet<_>>();
    for expected in [
        "actions_src_dev",
        "actions_src_ports_console",
        "actions_src_ports_systemconsole",
        "actions_src_ports_intent",
    ] {
        assert!(targets.contains(expected), "{expected}: {targets:?}");
    }
    assert!(!targets.contains("dev"));
    assert_no_dangling_extraction_edges(&f.result);
    assert_no_dev_concept_in_build(&f.root);
}
