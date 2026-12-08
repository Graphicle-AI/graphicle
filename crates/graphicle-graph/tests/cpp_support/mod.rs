// Adapted from Graphify 0.9.106 to 0.9.120, Apache-2.0; see NOTICE.md.
// Upstream: tests/test_cpp_alias_member_resolution.py,
// tests/test_cpp_inherited_member_resolution.py
//! Shared harness of the C++ member-resolution tests: a temporary corpus,
//! and the calls of one caller with the qualified owner of each target.
#![allow(dead_code)]
use graphicle::api::{ExtractOptions, extract};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Corpus {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Corpus {
    pub fn new() -> Self {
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
    pub fn options(&self) -> ExtractOptions {
        ExtractOptions {
            root: Some(self.root.clone()),
            cache_root: Some(self.root.join("cache")),
            parallel: false,
            ..Default::default()
        }
    }
    pub fn extract(&self, paths: &[PathBuf]) -> Value {
        extract(paths, &self.options()).unwrap()
    }
    /// An incremental run of `paths` with the rest of the graph as context.
    pub fn extract_with_context(
        &self,
        paths: &[PathBuf],
        nodes: Vec<Value>,
        edges: Vec<Value>,
    ) -> Value {
        extract(
            paths,
            &ExtractOptions {
                resolution_context_nodes: nodes,
                resolution_context_edges: edges,
                ..self.options()
            },
        )
        .unwrap()
    }
    /// Write `files` in order and extract them all.
    pub fn run(&self, files: &[(&str, &str)]) -> (Vec<PathBuf>, Value) {
        let paths = files
            .iter()
            .map(|(name, text)| self.write(name, text))
            .collect::<Vec<_>>();
        let result = self.extract(&paths);
        (paths, result)
    }
}

pub type Call = (Option<String>, String, String);

/// `_calls`: (owner's `_cpp_qualified`, callee label, confidence) of each
/// call from the node labelled `caller`.
pub fn calls(result: &Value, caller: &str) -> BTreeSet<Call> {
    calls_list(result, caller).into_iter().collect()
}

pub fn calls_list(result: &Value, caller: &str) -> Vec<Call> {
    let nodes = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n))
        .collect::<BTreeMap<_, _>>();
    let edges = result["edges"].as_array().unwrap();
    let mut owners = BTreeMap::new();
    for e in edges {
        if matches!(e["relation"].as_str(), Some("method" | "defines")) {
            owners.insert(
                e["target"].as_str().unwrap().to_string(),
                nodes
                    .get(e["source"].as_str().unwrap())
                    .and_then(|n| n["_cpp_qualified"].as_str())
                    .map(str::to_string),
            );
        }
    }
    edges
        .iter()
        .filter(|e| {
            e["relation"] == "calls"
                && nodes
                    .get(e["source"].as_str().unwrap())
                    .is_some_and(|n| n["label"] == caller)
        })
        .map(|e| {
            let target = e["target"].as_str().unwrap();
            (
                owners.get(target).cloned().flatten(),
                nodes[target]["label"].as_str().unwrap().to_string(),
                e["confidence"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

pub fn call(owner: &str, label: &str, confidence: &str) -> Call {
    (Some(owner.into()), label.into(), confidence.into())
}

pub fn set(items: &[Call]) -> BTreeSet<Call> {
    items.iter().cloned().collect()
}

/// The incremental view: the original graph with its member edges, plus a
/// fresh run of the caller's file against the rest as context.
pub fn combine(original: &Value, fresh: &Value) -> Value {
    let mut nodes = original["nodes"].as_array().unwrap().clone();
    nodes.extend(fresh["nodes"].as_array().unwrap().iter().cloned());
    let mut edges = original["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| matches!(e["relation"].as_str(), Some("method" | "defines")))
        .cloned()
        .collect::<Vec<_>>();
    edges.extend(fresh["edges"].as_array().unwrap().iter().cloned());
    json!({"nodes": nodes, "edges": edges})
}

/// The nodes and edges of `result` not from `file`.
pub fn context(result: &Value, file: &str) -> (Vec<Value>, Vec<Value>) {
    let keep = |items: &Value| {
        items
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| v["source_file"] != file)
            .cloned()
            .collect::<Vec<_>>()
    };
    (keep(&result["nodes"]), keep(&result["edges"]))
}

pub fn path_of(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}
