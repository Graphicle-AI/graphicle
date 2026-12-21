// Adapted from Graphify 0.9.132, Apache-2.0; see NOTICE.md.
//! Shared harness of the Graphify 0.9.132 compatibility tests: a temporary
//! corpus extracted the way upstream's tests call `extract`, and lookups by
//! label.
#![allow(dead_code)]
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Extensions passed to `extract`; manifests such as `go.mod` or
/// `composer.json` are written to the corpus but not extracted, as the
/// detect step would not route them to the code extractors.
const CODE: &[&str] = &[
    "go", "kt", "kts", "py", "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "php", "md",
];

pub struct Corpus {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Corpus {
    pub fn new() -> Self {
        graphicle::rcfile::set_language_overrides(None);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        Self { _dir: dir, root }
    }
    pub fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
    pub fn write_all(&self, files: &[(&str, &str)]) -> Vec<PathBuf> {
        files
            .iter()
            .map(|(name, text)| self.write(name, text))
            .filter(|p| {
                p.extension()
                    .is_some_and(|e| CODE.contains(&e.to_string_lossy().as_ref()))
            })
            .collect()
    }
    pub fn options(&self) -> ExtractOptions {
        ExtractOptions {
            root: Some(self.root.clone()),
            cache_root: Some(self.root.join("graphify-out")),
            parallel: false,
            ..Default::default()
        }
    }
    pub fn extract(&self, paths: &[PathBuf]) -> Value {
        extract(paths, &self.options()).unwrap()
    }
    /// Writes `files` and extracts the code files among them.
    pub fn run(&self, files: &[(&str, &str)]) -> Value {
        let paths = self.write_all(files);
        self.extract(&paths)
    }
    pub fn rel(&self, file: &str) -> String {
        rel(&self.root, file)
    }
}

pub fn rel(root: &Path, file: &str) -> String {
    let file = file.replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    file.strip_prefix(&format!("{root}/"))
        .unwrap_or(&file)
        .to_string()
}

pub fn nodes(result: &Value) -> &Vec<Value> {
    result["nodes"].as_array().unwrap()
}

pub fn edges(result: &Value) -> &Vec<Value> {
    result
        .get("edges")
        .or_else(|| result.get("links"))
        .and_then(Value::as_array)
        .unwrap()
}

pub fn labelled<'a>(result: &'a Value, label: &str) -> Vec<&'a Value> {
    nodes(result)
        .iter()
        .filter(|n| n["label"] == label)
        .collect()
}

/// The one node labelled `label`; panics with the labels seen otherwise.
pub fn node<'a>(result: &'a Value, label: &str) -> &'a Value {
    let found = labelled(result, label);
    assert_eq!(found.len(), 1, "{label}: {:?}", all_labels(result));
    found[0]
}

pub fn id_of(result: &Value, label: &str) -> String {
    node(result, label)["id"].as_str().unwrap().to_string()
}

pub fn label_of(result: &Value, id: &str) -> String {
    nodes(result)
        .iter()
        .find(|n| n["id"] == id)
        .and_then(|n| n["label"].as_str())
        .unwrap_or(id)
        .to_string()
}

pub fn all_labels(result: &Value) -> Vec<String> {
    nodes(result)
        .iter()
        .map(|n| n["label"].as_str().unwrap_or("").to_string())
        .collect()
}

/// Labels of the targets of `relation` edges leaving `id`.
pub fn targets_from(result: &Value, id: &str, relation: &str) -> BTreeSet<String> {
    edges(result)
        .iter()
        .filter(|e| e["source"] == id && e["relation"] == relation)
        .map(|e| label_of(result, e["target"].as_str().unwrap_or("")))
        .collect()
}

/// Ids of the targets of `relation` edges leaving `id`.
pub fn target_ids_from(result: &Value, id: &str, relation: &str) -> BTreeSet<String> {
    edges(result)
        .iter()
        .filter(|e| e["source"] == id && e["relation"] == relation)
        .map(|e| e["target"].as_str().unwrap_or("").to_string())
        .collect()
}

/// `(source label, target label)` of every `relation` edge.
pub fn pairs(result: &Value, relation: &str) -> BTreeSet<(String, String)> {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == relation)
        .map(|e| {
            (
                label_of(result, e["source"].as_str().unwrap_or("")),
                label_of(result, e["target"].as_str().unwrap_or("")),
            )
        })
        .collect()
}

/// `(source id, target id)` of every `relation` edge.
pub fn id_pairs(result: &Value, relation: &str) -> BTreeSet<(String, String)> {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == relation)
        .map(|e| {
            (
                e["source"].as_str().unwrap_or("").to_string(),
                e["target"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}
