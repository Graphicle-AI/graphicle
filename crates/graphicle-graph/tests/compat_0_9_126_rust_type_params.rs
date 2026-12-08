// Adapted from Graphify 0.9.126 (ad53de2e, #5680), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_rust_type_parameter_references.py
//! Rust generic parameters are placeholders, not types the graph can
//! reference: no `references` edge or sourceless stub for them, while real
//! and qualified types keep theirs.
use graphicle::api::{ExtractOptions, extract};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const LIB: &str = r#"pub trait Runtime {}
pub trait Named {
    fn name(&self) -> String;
}

pub struct App<R: Runtime> {
    runtime: R,
}

impl<R: Runtime> App<R> {
    pub fn runtime(&self) -> &R {
        &self.runtime
    }
}

pub fn spawn<R: Runtime, F: Fn() -> R>(make: F) -> App<R> {
    App { runtime: make() }
}

impl<T: Clone> Named for T {
    fn name(&self) -> String {
        String::new()
    }
}

pub fn first<T>(items: Vec<T>) -> Option<T> {
    items.into_iter().next()
}

pub struct Wrap<W>(W);

pub enum Either<A, B> {
    Left(A),
    Right { value: B },
}

pub struct Buf<const N: usize> {
    data: [u8; N],
}

pub trait Store<K> {
    fn get(&self, key: K) -> Option<App<K>>;
}

pub trait Sub<Q>: Store<Q> {}

impl<V: Clone> Store<V> for Wrap<V> {
    fn get(&self, key: V) -> Option<App<V>> {
        None
    }
}

impl<C> Wrap<C> {
    const EMPTY: Option<Wrap<C>> = None;
}

pub mod tree {
    pub struct Node;
    pub struct Error;
}

pub fn convert<Node: Clone>(input: Node, real: tree::Node) -> tree::Node {
    real
}

pub struct Wrapper<Error> {
    inner: Error,
    cause: tree::Error,
}

pub enum Msg<Node> {
    Local(Node),
    Remote(crate::tree::Node),
}
"#;

const OTHER: &str = "pub struct R;\n\npub fn make_r() -> R {\n    R\n}\n";

const PARAMS: [&str; 11] = ["R", "F", "T", "W", "A", "B", "N", "K", "Q", "V", "C"];

fn run(root: &Path, files: &[&str]) -> Value {
    let paths = files.iter().map(|f| root.join(f)).collect::<Vec<_>>();
    extract(
        &paths,
        &ExtractOptions {
            root: Some(root.to_path_buf()),
            cache_root: Some(root.join(".graphicle")),
            parallel: false,
            ..Default::default()
        },
    )
    .unwrap()
}

/// The built graph as node-link data.
fn graph(root: &Path) -> Value {
    fs::write(root.join("lib.rs"), LIB).unwrap();
    fs::write(root.join("other.rs"), OTHER).unwrap();
    let mut result = run(root, &["lib.rs", "other.rs"]);
    let mut d = graphicle::build::Diagnostics::default();
    graphicle::build::build_from_json(&mut result, false, Some(root), &mut d)
        .unwrap()
        .to_node_link("links")
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// (source label, target label, target file name) of every `references`
/// edge, in its declared direction.
fn references(graph: &Value) -> BTreeSet<(String, String, String)> {
    let nodes: BTreeMap<String, &Value> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (text(&n["id"]), n))
        .collect();
    graph["links"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["relation"] == "references")
        .map(|e| {
            let su = nodes[&text(e.get("_src").unwrap_or(&e["source"]))];
            let sv = nodes[&text(e.get("_tgt").unwrap_or(&e["target"]))];
            let file = text(&sv["source_file"]);
            let name = Path::new(&file)
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default();
            (text(&su["label"]), text(&sv["label"]), name)
        })
        .collect()
}

#[test]
fn type_parameters_emit_no_references() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let graph = graph(&root);
    let leaked: Vec<_> = references(&graph)
        .into_iter()
        .filter(|(src, tgt, file)| {
            PARAMS.contains(&tgt.as_str()) && !(src == "make_r()" && file == "other.rs")
        })
        .collect();
    assert!(leaked.is_empty(), "type parameters leaked: {leaked:?}");
    let sourceless: Vec<String> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            PARAMS.contains(&text(&n["label"]).as_str())
                && !n
                    .get("source_file")
                    .is_some_and(|s| s.as_str().is_some_and(|s| !s.is_empty()))
        })
        .map(|n| text(&n["label"]))
        .collect();
    assert!(sourceless.is_empty(), "phantom stubs: {sourceless:?}");
}

#[test]
fn real_types_are_still_referenced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let refs = references(&graph(&root));
    let has = |a: &str, b: &str, c: &str| refs.contains(&(a.into(), b.into(), c.into()));
    assert!(has("spawn()", "App", "lib.rs"), "{refs:?}");
    assert!(has(".get()", "App", "lib.rs"), "{refs:?}");
    assert!(has(".EMPTY", "Wrap", "lib.rs"), "{refs:?}");
    assert!(has("make_r()", "R", "other.rs"), "{refs:?}");
    assert!(
        !refs
            .iter()
            .any(|(src, tgt, _)| src != "make_r()" && tgt == "R"),
        "{refs:?}"
    );
}

#[test]
fn qualified_path_matching_a_type_parameter_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("lib.rs"), LIB).unwrap();
    let result = run(&root, &["lib.rs"]);
    let labels: BTreeMap<String, String> = result["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (text(&n["id"]), text(&n["label"])))
        .collect();
    let mut counts: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for e in result["edges"].as_array().unwrap() {
        let src = labels.get(&text(&e["source"])).cloned().unwrap_or_default();
        if e["relation"] != "references" || !["convert()", "Wrapper", "Msg"].contains(&src.as_str())
        {
            continue;
        }
        let tgt = labels.get(&text(&e["target"])).cloned().unwrap_or_default();
        *counts.entry((src, tgt, text(&e["context"]))).or_default() += 1;
    }
    let row = |a: &str, b: &str, c: &str| ((a.to_string(), b.to_string(), c.to_string()), 1usize);
    assert_eq!(
        counts,
        BTreeMap::from([
            row("convert()", "Node", "parameter_type"),
            row("convert()", "Node", "return_type"),
            row("Wrapper", "Error", "field"),
            row("Msg", "Node", "field"),
        ])
    );
}
