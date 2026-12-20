// Adapted from Graphify 0.9.131 (8547768c, #6112), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_kotlin_negated_receiver.py
//! Kotlin: `!Rule.ready()` keeps its receiver (the grammar attaches the
//! prefix `!` to `Rule`), so the call still resolves; an explicitly grouped
//! `(!rule).ready()` emits no edge.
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

fn labels(result: &Value) -> BTreeMap<String, String> {
    result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap().to_string(),
                n["label"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn relative(root: &Path, file: &str) -> String {
    let file = file.replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    file.strip_prefix(&format!("{root}/"))
        .unwrap_or(&file)
        .to_string()
}

#[test]
fn negated_object_call_keeps_imported_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let result = run(
        &root,
        &[
            (
                "Other.kt",
                "package other\nobject Rule {\n    fun ready(): Boolean = false\n}\n",
            ),
            (
                "Rule.kt",
                "package support\nobject Rule {\n    fun ready(): Boolean = true\n}\n",
            ),
            (
                "Use.kt",
                "package ui
import support.Rule
class Entry {
    fun positive() = Rule.ready()
    fun negative() = !Rule.ready()
    fun grouped() = !(Rule.ready())
}
",
            ),
        ],
    );
    let labels = labels(&result);
    let callers: BTreeSet<(String, String)> = edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && labels[e["target"].as_str().unwrap()] == ".ready()"
        })
        .map(|e| {
            (
                labels[e["source"].as_str().unwrap()].clone(),
                e["source_location"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        callers,
        BTreeSet::from([
            (".positive()".into(), "L4".into()),
            (".negative()".into(), "L5".into()),
            (".grouped()".into(), "L6".into()),
        ])
    );
    let targets: BTreeSet<&str> = edges(&result)
        .iter()
        .filter(|e| e["relation"] == "calls")
        .filter_map(|e| e["target"].as_str())
        .collect::<Vec<_>>()
        .into_iter()
        .collect();
    let files: BTreeSet<String> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["id"].as_str().is_some_and(|id| targets.contains(id)))
        .map(|n| relative(&root, n["source_file"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(files, BTreeSet::from(["Rule.kt".to_string()]));
}

#[test]
fn negated_typed_receiver_and_grouped_operand() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let result = run(
        &root,
        &[
            (
                "Rule.kt",
                "package support\nclass Rule {\n    fun ready(): Boolean = true\n}\n",
            ),
            (
                "Use.kt",
                "package support
fun check(rule: Rule) = !rule.ready()
fun grouped(rule: Boolean) = (!rule).ready()
fun safe(rule: Rule?) = rule?.ready()
",
            ),
        ],
    );
    let labels = labels(&result);
    let lines: BTreeSet<String> = edges(&result)
        .iter()
        .filter(|e| {
            e["relation"] == "calls" && labels[e["target"].as_str().unwrap()] == ".ready()"
        })
        .map(|e| e["source_location"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(lines, BTreeSet::from(["L2".to_string(), "L4".to_string()]));
}
