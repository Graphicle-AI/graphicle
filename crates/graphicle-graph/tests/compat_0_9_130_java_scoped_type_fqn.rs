// Adapted from Graphify 0.9.130 (2a363aa7, #5998), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_java_scoped_type_fqn.py
//! Java same-package type references do not depend on file order: an
//! anonymous class, a nested type and an enum constant never claim a
//! package-level name, and a simple name resolves in the enclosing types
//! first. Each corpus is extracted in both orders.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn run(root: &Path, files: &[(&str, &str)], reverse: bool) -> Value {
    let mut paths: Vec<PathBuf> = files
        .iter()
        .map(|(rel, text)| write(&root.join(rel), text))
        .collect();
    if reverse {
        paths.reverse();
    }
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join(".cache")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn targets(result: &Value, source_suffix: &str, relation: &str) -> BTreeSet<String> {
    result["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["relation"] == relation
                && e["source"]
                    .as_str()
                    .is_some_and(|s| s.ends_with(source_suffix))
        })
        .map(|e| e["target"].as_str().unwrap().to_string())
        .collect()
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

#[test]
fn anonymous_class_does_not_shadow_same_package_interface() {
    for reverse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let result = run(
            &root,
            &[
                (
                    "src/main/java/com/acme/Factory.java",
                    "package com.acme;\npublic interface Factory { Object create(String n); }\n",
                ),
                (
                    "src/main/java/com/acme/Registry.java",
                    "package com.acme;\npublic class Registry {\n  public void register(Factory f) {}\n}\n",
                ),
                (
                    "src/main/java/com/acme/UpperFactory.java",
                    "package com.acme;\npublic class UpperFactory implements Factory {\n  public Object create(String n) { return n; }\n}\n",
                ),
                (
                    "src/test/java/com/acme/RegistryTest.java",
                    "package com.acme;\npublic class RegistryTest {\n  public void testRegister() {\n    new Registry().register(new Factory() {\n      public Object create(String n) { return n; }\n    });\n  }\n}\n",
                ),
            ],
            reverse,
        );
        let real = set(&["src_main_java_com_acme_factory_factory"]);
        assert_eq!(
            targets(&result, "_upperfactory_upperfactory", "implements"),
            real,
            "reverse={reverse}"
        );
        assert_eq!(
            targets(&result, "_registry_registry_register", "references"),
            real,
            "reverse={reverse}"
        );
    }
}

#[test]
fn nested_type_resolves_in_its_own_outer_class() {
    for reverse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let result = run(
            &root,
            &[
                (
                    "p/CollectionFactory.java",
                    "package p;\npublic class CollectionFactory {\n  static final class Adapter {}\n}\n",
                ),
                (
                    "p/ReflectiveFactory.java",
                    "package p;\npublic class ReflectiveFactory {\n  abstract static class Adapter {}\n  static final class RecordAdapter extends Adapter {}\n}\n",
                ),
            ],
            reverse,
        );
        assert_eq!(
            targets(&result, "_reflectivefactory_recordadapter", "inherits"),
            set(&["p_reflectivefactory_reflectivefactory_adapter"]),
            "reverse={reverse}"
        );
    }
}

#[test]
fn enum_constant_does_not_answer_for_a_class() {
    for reverse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let result = run(
            &root,
            &[
                (
                    "p/CollectionTest.java",
                    "package p;\npublic class CollectionTest {\n  enum MyEnum { A, B }\n}\n",
                ),
                (
                    "p/AdapterTest.java",
                    "package p;\npublic class AdapterTest {\n  static class A {}\n  static final class B extends A {}\n}\n",
                ),
            ],
            reverse,
        );
        assert_eq!(
            targets(&result, "_adaptertest_adaptertest_b", "inherits"),
            set(&["p_adaptertest_adaptertest_a"]),
            "reverse={reverse}"
        );
    }
}

#[test]
fn anonymous_class_body_sees_types_of_enclosing_class() {
    for reverse in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let result = run(
            &root,
            &[
                (
                    "p/Other.java",
                    "package p;\npublic class Other {\n  static class Item {}\n}\n",
                ),
                (
                    "p/Holder.java",
                    "package p;\npublic class Holder {\n  static class Item {}\n  void run() {\n    Runnable r = new Runnable() {\n      public void run() { Item i = make(); }\n      Item make() { return null; }\n    };\n  }\n}\n",
                ),
            ],
            reverse,
        );
        let refs: BTreeSet<String> = result["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                e["relation"] == "references"
                    && e["source"]
                        .as_str()
                        .is_some_and(|s| s.contains("_object_runnable_"))
            })
            .map(|e| e["target"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(refs, set(&["p_holder_holder_item"]), "reverse={reverse}");
    }
}
