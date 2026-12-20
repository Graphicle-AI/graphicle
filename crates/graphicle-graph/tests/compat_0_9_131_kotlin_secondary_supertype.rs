// Adapted from Graphify 0.9.131 (19b51eb4, #6110), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_secondary_supertype.py
//! Kotlin: a bare supertype (`class Secondary : Base` with a secondary
//! constructor) is `inherits` when it resolves to exactly one Kotlin class,
//! through the file's imports and aliases; an interface or an unresolved
//! name stays `implements`.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn run(root: &Path, files: &[(&str, &str)]) -> Value {
    let paths: Vec<PathBuf> = files
        .iter()
        .map(|(name, body)| {
            let path = root.join(name);
            std::fs::write(&path, body).unwrap();
            path
        })
        .collect();
    let cache = tempfile::tempdir().unwrap();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(cache.path().to_path_buf()),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

fn edges(result: &Value) -> Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
        .clone()
}

fn nodes(result: &Value) -> BTreeMap<String, Value> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

fn label(nodes: &BTreeMap<String, Value>, id: &Value) -> String {
    nodes[id.as_str().unwrap()]["label"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

#[test]
fn secondary_constructor_keeps_class_and_interface_edges_distinct() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let result = run(
        &root,
        &[
            (
                "Types.kt",
                "package demo\nopen class Base\ninterface Contract\ninterface Marker\n",
            ),
            (
                "Clients.kt",
                "package demo
class Primary : Base(), Contract
class Secondary : Base, Contract, Marker {
    constructor() : super()
}
class OnlyContract : Contract
class External : Missing {
    constructor() : super()
}
",
            ),
        ],
    );
    let nodes = nodes(&result);
    let found: BTreeMap<(String, String), (String, String)> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "implements" || e["relation"] == "inherits")
        .map(|e| {
            (
                (label(&nodes, &e["source"]), label(&nodes, &e["target"])),
                (
                    e["relation"].as_str().unwrap().to_string(),
                    e["source_location"].as_str().unwrap().to_string(),
                ),
            )
        })
        .collect();
    let at = |a: &str, b: &str| found[&(a.to_string(), b.to_string())].clone();
    assert_eq!(at("Primary", "Base"), ("inherits".into(), "L2".into()));
    assert_eq!(at("Secondary", "Base"), ("inherits".into(), "L3".into()));
    assert_eq!(
        at("Secondary", "Contract"),
        ("implements".into(), "L3".into())
    );
    assert_eq!(
        at("Secondary", "Marker"),
        ("implements".into(), "L3".into())
    );
    assert_eq!(
        at("OnlyContract", "Contract"),
        ("implements".into(), "L6".into())
    );
    assert_eq!(
        at("External", "Missing"),
        ("implements".into(), "L7".into())
    );
    assert!(
        edges(&result)
            .iter()
            .all(|e| e.get("_kotlin_supertype").is_none())
    );
}

#[test]
fn imported_and_aliased_superclasses_beat_unrelated_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let result = run(
        &root,
        &[
            (
                "Unrelated.kt",
                "package unrelated\ninterface Base\nopen class Contract\n",
            ),
            (
                "Bases.kt",
                "package api\nopen class Base\nopen class Other\n",
            ),
            (
                "Clients.kt",
                "package app
import api.Base
import api.Other as Parent
interface Contract
class First : Base, Contract {
    constructor() : super()
}
class Second : Parent {
    constructor() : super()
}
",
            ),
        ],
    );
    let nodes = nodes(&result);
    let root_text = root.to_string_lossy().replace('\\', "/");
    let found: BTreeSet<(String, String, String, String)> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "implements" || e["relation"] == "inherits")
        .map(|e| {
            let file = nodes[e["target"].as_str().unwrap()]["source_file"]
                .as_str()
                .unwrap_or("")
                .replace('\\', "/");
            let file = file
                .strip_prefix(&format!("{root_text}/"))
                .unwrap_or(&file)
                .to_string();
            (
                label(&nodes, &e["source"]),
                e["relation"].as_str().unwrap().to_string(),
                label(&nodes, &e["target"]),
                file,
            )
        })
        .collect();
    let expected: BTreeSet<(String, String, String, String)> = [
        ("First", "inherits", "Base", "Bases.kt"),
        ("First", "implements", "Contract", "Clients.kt"),
        ("Second", "inherits", "Other", "Bases.kt"),
    ]
    .into_iter()
    .map(|(a, b, c, d)| (a.into(), b.into(), c.into(), d.into()))
    .collect();
    assert_eq!(found, expected);
}
