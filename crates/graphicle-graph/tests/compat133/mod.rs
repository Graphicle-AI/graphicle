// Adapted from Graphify 0.9.133, Apache-2.0; see NOTICE.md.
//! Shared harness of the Graphify 0.9.133 compatibility tests: the 0.9.132
//! one, plus runs of the commands on a project, to compare an incremental
//! run with a full build.
#![allow(dead_code)]
#[path = "../compat132/mod.rs"]
mod compat132;
pub use compat132::*;

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Writes `files` to a fresh corpus and extracts every one of them.
pub fn run(files: &[(&str, &str)]) -> Value {
    let corpus = Corpus::new();
    let paths = write_all(&corpus, files);
    corpus.extract(&paths)
}

pub fn write_all(corpus: &Corpus, files: &[(&str, &str)]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|(name, text)| corpus.write(name, text))
        .collect()
}

/// Whether `caller` has a `calls` edge to `callee`, by label.
pub fn calls(result: &Value, caller: &str, callee: &str) -> bool {
    pairs(result, "calls").contains(&(caller.to_string(), callee.to_string()))
}

/// Each method's owner label by the method's id.
pub fn owners(result: &Value) -> BTreeMap<String, String> {
    edges(result)
        .iter()
        .filter(|e| e["relation"] == "method")
        .map(|e| {
            (
                e["target"].as_str().unwrap().to_string(),
                label_of(result, e["source"].as_str().unwrap()),
            )
        })
        .collect()
}

pub fn source_of(result: &Value, id: &str) -> String {
    nodes(result)
        .iter()
        .find(|n| n["id"] == id)
        .and_then(|n| n["source_file"].as_str())
        .unwrap_or("")
        .replace('\\', "/")
}

/// The commands an incremental run and a full build are compared under.
pub const COMMANDS: [&str; 2] = ["update", "extract"];

pub fn cli(project: &Path, command: &str) -> String {
    let path = project.to_str().unwrap();
    let args: Vec<&str> = match command {
        "update" => vec!["update", path],
        _ => vec!["extract", path, "--code-only", "--no-cluster"],
    };
    let out = graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(out.exit_code, 0, "{command}: {}{}", out.stdout, out.stderr);
    format!("{}{}", out.stdout, out.stderr)
}

pub fn graph(project: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(project.join(".graphicle/graph.json")).unwrap())
        .unwrap()
}

/// `(source, target, relation, confidence)`.
pub type Edge = (String, String, String, String);
pub type Shape = (BTreeSet<String>, BTreeSet<Edge>);

pub fn edge(source: &str, target: &str, relation: &str, confidence: &str) -> Edge {
    (
        source.into(),
        target.into(),
        relation.into(),
        confidence.into(),
    )
}

pub fn shape(project: &Path) -> Shape {
    let graph = graph(project);
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let edges: BTreeSet<Edge> = edges(&graph)
        .iter()
        .map(|e| {
            (
                text(&e["source"]),
                text(&e["target"]),
                text(&e["relation"]),
                text(&e["confidence"]),
            )
        })
        .collect();
    let linked: BTreeSet<&String> = edges.iter().flat_map(|(s, t, _, _)| [s, t]).collect();
    // A repeated extract keeps a sourceless stub nothing references any more
    // (#5726); such orphans are left out, as upstream does.
    let nodes = nodes(&graph)
        .iter()
        .filter(|n| {
            n["source_file"].as_str().is_some_and(|s| !s.is_empty())
                || linked.contains(&text(&n["id"]))
        })
        .map(|n| text(&n["id"]))
        .collect();
    (nodes, edges)
}

/// Writes `files`; a `None` text deletes the file.
pub fn apply(root: &Path, files: &[(&str, Option<&str>)]) {
    for (rel, text) in files {
        let path = root.join(rel);
        match text {
            None => fs::remove_file(&path).unwrap(),
            Some(text) => {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
        }
    }
}

type Step<'a> = &'a [(&'a str, Option<&'a str>)];

/// Runs both commands on `before`, then on each step's edits, and requires
/// the graph after every step to equal a full build of the same files.
/// Returns the last shape.
pub fn matches_full_build(before: &[(&str, &str)], steps: &[Step<'_>]) -> Shape {
    let mut last = None;
    for command in COMMANDS {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let project = base.join("incremental/app");
        fs::create_dir_all(&project).unwrap();
        let mut files: BTreeMap<&str, &str> = before.iter().copied().collect();
        let write = |root: &Path, files: &BTreeMap<&str, &str>| {
            for (rel, text) in files {
                apply(root, &[(*rel, Some(*text))]);
            }
        };
        write(&project, &files);
        cli(&project, command);
        last = Some(shape(&project));
        for (i, step) in steps.iter().enumerate() {
            apply(&project, step);
            for (rel, text) in step.iter() {
                match text {
                    Some(text) => files.insert(*rel, *text),
                    None => files.remove(*rel),
                };
            }
            cli(&project, command);
            let full = base.join(format!("full{i}/app"));
            fs::create_dir_all(&full).unwrap();
            write(&full, &files);
            cli(&full, command);
            let (found, expected) = (shape(&project), shape(&full));
            assert_eq!(
                found.1.difference(&expected.1).collect::<Vec<_>>(),
                Vec::<&Edge>::new(),
                "{command} step {i}: edges only the incremental run has"
            );
            assert_eq!(
                expected.1.difference(&found.1).collect::<Vec<_>>(),
                Vec::<&Edge>::new(),
                "{command} step {i}: edges only the full build has"
            );
            assert_eq!(found.0, expected.0, "{command} step {i}: nodes");
            last = Some(found);
        }
    }
    last.unwrap()
}
