// Adapted from Graphify 0.9.112, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_c_include_resolution.py
//! Extraction changes ported from Graphify 0.9.112. Angle includes keep
//! their spelling (#5218): a directory-qualified one (`<liba/Bus.h>`)
//! resolves to a corpus header by path suffix, a bare one is left alone,
//! and a standard header (`<functional>`) never binds to a same-named
//! project header through the alias index.
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn root() -> (tempfile::TempDir, PathBuf) {
    graphicle::rcfile::set_language_overrides(None);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    (dir, root)
}

fn write(root: &Path, rel: &str, text: &str) -> PathBuf {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    path
}

fn run(root: &Path, files: &[PathBuf]) -> Value {
    extract(
        files,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.to_path_buf()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn angle_corpus(root: &Path) -> Vec<PathBuf> {
    vec![
        write(
            root,
            "liba/include/liba/Bus.h",
            "namespace a { class Bus { public: void send(); }; }\n",
        ),
        write(
            root,
            "libc/include/libc/functional.h",
            "namespace c { int compose(int x); }\n",
        ),
        write(
            root,
            "libb/src/user.cc",
            "#include <functional>\n#include <chrono>\n#include <liba/Bus.h>\nvoid use(a::Bus& bus) { bus.send(); }\n",
        ),
    ]
}

/// The ids `user.cc`'s `imports` edges reach in the built graph, and the
/// graph.
fn user_import_targets(result: &Value) -> (BTreeSet<String>, graphicle::graph::Graph) {
    let mut d = graphicle::build::Diagnostics::default();
    let g = graphicle::build::build_from_json(&mut result.clone(), true, None, &mut d).unwrap();
    let targets = g
        .iter_edges()
        .filter(|(_, _, e)| {
            e.attributes.get("relation") == Some(&json!("imports"))
                && e.attributes
                    .get("source_file")
                    .and_then(Value::as_str)
                    .is_some_and(|f| f.contains("user.cc"))
        })
        .map(|(_, v, _)| g.nodes()[v].id.as_str().unwrap().to_string())
        .collect();
    (targets, g)
}

#[test]
fn angle_include_with_directory_resolves_to_corpus_header() {
    let (_dir, root) = root();
    let files = angle_corpus(&root);
    let result = run(&root, &files);
    let bus = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| {
            n["label"] == "Bus.h"
                && n["source_file"]
                    .as_str()
                    .is_some_and(|f| f.ends_with("Bus.h"))
        })
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let angle = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "imports" && e["metadata"]["raw_include"] == "liba/Bus.h")
        .collect::<Vec<_>>();
    assert_eq!(angle.len(), 1);
    assert_eq!(angle[0]["metadata"]["include_kind"], "angle");
    assert_eq!(angle[0]["target"], bus.as_str());
    assert!(user_import_targets(&result).0.contains(&bus));
}

#[test]
fn angle_standard_header_not_bound_to_same_named_project_file() {
    let (_dir, root) = root();
    let files = angle_corpus(&root);
    let result = run(&root, &files);
    let project = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["source_file"]
                .as_str()
                .is_some_and(|f| f.ends_with("functional.h"))
        })
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect::<BTreeSet<_>>();
    let (targets, g) = user_import_targets(&result);
    assert!(targets.is_disjoint(&project), "{targets:?}");
    assert!(targets.contains("functional"));
    assert!(targets.contains("chrono"));
    let functional = g.node_index(&json!("functional")).unwrap();
    assert_eq!(
        g.nodes()[functional].attributes.get("external"),
        Some(&json!(true))
    );
}

#[test]
fn angle_include_without_directory_is_not_path_resolved() {
    let (_dir, root) = root();
    let cfg = write(&root, "cfg/config.h", "#define CFG 1\n");
    let main = write(
        &root,
        "src/main.c",
        "#include <config.h>\nint main(void) { return CFG; }\n",
    );
    let result = run(&root, &[main, cfg]);
    let edges = result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == "imports"
                && e["source_file"]
                    .as_str()
                    .is_some_and(|f| f.contains("main.c"))
        })
        .collect::<Vec<_>>();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["target"], "config");
    assert_eq!(
        edges[0]["metadata"],
        json!({"raw_include": "config.h", "include_kind": "angle"})
    );
}
