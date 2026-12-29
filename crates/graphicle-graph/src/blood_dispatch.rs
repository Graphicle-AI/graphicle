// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/blood_dispatch.py
//! Qualified calls of Blood code. The extractor keeps the whole dotted path
//! of a call that is nothing but identifiers (`blood_path`); this pass turns
//! it into an INFERRED `calls` edge:
//!
//! - `Cart.new(2)`: the receiver names a type, so the call goes to that
//!   type's method `.new()`;
//! - `std.num.by_key(x)`: the leading segments name a namespace, so the call
//!   goes to the free function `by_key` that namespace contains.
//!
//! A target is taken when it is the only one of the corpus or, failing that,
//! the only one of the caller's file; anything else gets no edge.
use crate::{
    Result,
    extract::per_file::PerFile,
    resolver_registry::{Rec, append_edges, at, edge_record, rs},
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub fn resolve_blood_dispatch_calls(
    per_file: &[Value],
    nodes: &[Value],
    edges: &mut Vec<Value>,
) -> Result<()> {
    resolve_blood_dispatch_calls_any(per_file, nodes, edges)
}

/// What the pass knows of the graph's Blood nodes.
#[derive(Default)]
struct Declared<'a> {
    labels: FxHashMap<&'a str, &'a str>,
    /// The source file of each Blood node.
    files: FxHashMap<&'a str, &'a str>,
    /// Free functions by name.
    functions: FxHashMap<&'a str, FxHashSet<&'a str>>,
    /// Every other node that is no method, by label: types among them.
    named: FxHashMap<&'a str, FxHashSet<&'a str>>,
}

impl<'a> Declared<'a> {
    fn new(nodes: &'a [Value]) -> Self {
        let mut declared = Self::default();
        for node in nodes {
            let id = rs(node, "id");
            if id.is_empty() {
                continue;
            }
            let (label, file) = (rs(node, "label"), rs(node, "source_file"));
            declared.labels.insert(id, label);
            if !file.ends_with(".blood") {
                continue;
            }
            declared.files.insert(id, file);
            if label.starts_with('.') {
                continue;
            }
            if let Some(name) = label.strip_suffix("()") {
                declared.functions.entry(name).or_default().insert(id);
            } else if !label.is_empty() && !label.contains('(') {
                declared.named.entry(label).or_default().insert(id);
            }
        }
        declared
    }
    /// The one candidate that is not the caller: of the corpus or, among
    /// several, of the caller's file.
    fn choose<'c>(&self, candidates: &FxHashSet<&'c str>, caller: &str) -> Option<&'c str> {
        let others = || candidates.iter().copied().filter(|id| *id != caller);
        let file = self.files.get(caller);
        only(others()).or_else(|| only(others().filter(|id| self.files.get(id) == file)))
    }
}

/// The one id of `ids`, when there is exactly one.
fn only<'c>(mut ids: impl Iterator<Item = &'c str>) -> Option<&'c str> {
    ids.next().filter(|_| ids.next().is_none())
}

/// [`resolve_blood_dispatch_calls`] over the per-file results and the edges
/// in either form.
pub fn resolve_blood_dispatch_calls_any<P: PerFile, E: Rec>(
    per_file: &[P],
    nodes: &[Value],
    edges: &mut Vec<E>,
) -> Result<()> {
    let declared = Declared::new(nodes);
    if declared.files.is_empty() {
        return Ok(());
    }
    // The methods of each owner by name, and what contains each node.
    let mut methods: FxHashMap<(&str, &str), FxHashSet<&str>> = FxHashMap::default();
    let mut containers: FxHashMap<&str, &str> = FxHashMap::default();
    let mut called: FxHashSet<(String, String)> = FxHashSet::default();
    for edge in &*edges {
        let (source, target) = (rs(edge, "source"), rs(edge, "target"));
        match rs(edge, "relation") {
            "method" if declared.files.contains_key(source) => {
                if let Some(name) = declared
                    .labels
                    .get(target)
                    .and_then(|label| label.strip_prefix('.')?.strip_suffix("()"))
                {
                    methods.entry((source, name)).or_default().insert(target);
                }
            }
            "contains" if declared.files.contains_key(target) => {
                containers.insert(target, source);
            }
            // Only a Blood node's calls are compared with.
            "calls" | "indirect_call" if declared.files.contains_key(source) => {
                called.insert((source.into(), target.into()));
            }
            _ => {}
        }
    }
    let mut added: Vec<E> = vec![];
    for call in per_file.iter().flat_map(|r| r.raw_calls().unwrap_or(&[])) {
        let (caller, callee) = (rs(call, "caller_nid"), rs(call, "callee"));
        let Some(path) = at(call, "blood_path").as_array().filter(|p| p.len() >= 2) else {
            continue;
        };
        if at(call, "is_member_call") != &Value::Bool(true)
            || callee.is_empty()
            || !declared.files.contains_key(caller)
        {
            continue;
        }
        let path = path
            .iter()
            .map(|segment| segment.as_str().unwrap_or(""))
            .collect::<Vec<_>>();
        let receiver = path[path.len() - 2];
        let mut target = None;
        if receiver.chars().next().is_some_and(char::is_uppercase) {
            let candidates = declared
                .named
                .get(receiver)
                .into_iter()
                .flatten()
                .filter_map(|owner| methods.get(&(*owner, callee)))
                .flatten()
                .copied()
                .collect();
            target = declared.choose(&candidates, caller);
        }
        if target.is_none() {
            let namespace = path[..path.len() - 1].join(".");
            let candidates = declared
                .functions
                .get(callee)
                .into_iter()
                .flatten()
                .copied()
                .filter(|function| {
                    let container = containers.get(function).copied().unwrap_or("");
                    declared.labels.get(container).copied().unwrap_or("") == namespace
                })
                .collect();
            target = declared.choose(&candidates, caller);
        }
        let Some(target) = target else {
            continue;
        };
        if !called.insert((caller.into(), target.into())) {
            continue;
        }
        added.push(edge_record(json!({
            "source": caller, "target": target, "relation": "calls",
            "confidence": "INFERRED", "context": "call",
            "source_file": at(call, "source_file"),
            "source_location": at(call, "source_location"), "weight": 1.0,
        })));
    }
    append_edges(edges, added);
    Ok(())
}

/// The words of a text. A path that names a declaration has all the words of
/// its container's name and of its own.
fn words(text: &str) -> BTreeSet<&str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect()
}

/// What one file declares that a call's path can name, with how often: a type
/// or a namespace by its label, a function or a method by its container's
/// label and its own.
fn declarations<'a>(
    nodes: impl Iterator<Item = &'a Value>,
    edges: &'a [Value],
) -> BTreeMap<String, usize> {
    let labels: FxHashMap<&str, &str> = nodes.map(|n| (rs(n, "id"), rs(n, "label"))).collect();
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    let mut add = |name: String| *found.entry(name).or_default() += 1;
    for label in labels.values().filter(|label| !label.contains('(')) {
        add((*label).to_owned());
    }
    let mut seen = FxHashSet::default();
    for edge in edges {
        let (source, target) = (rs(edge, "source"), rs(edge, "target"));
        if matches!(rs(edge, "relation"), "method" | "contains")
            && let (Some(container), Some(label)) = (labels.get(source), labels.get(target))
            && label.ends_with("()")
            && seen.insert((source, target))
        {
            add(format!("{container} {label}"));
        }
    }
    found
}

/// The declarations that the Blood files among `targets` and `deleted` gained
/// or lost, against the stored graph: a call in an unchanged file can get or
/// lose its one target by them. Upstream has no such step and keeps such a
/// call as it was until its own file changes.
pub(crate) fn changed_declarations(
    targets: &[PathBuf],
    deleted: &BTreeSet<String>,
    stored_nodes: &[Value],
    stored_edges: &[Value],
    identity: &dyn Fn(&str) -> Option<String>,
) -> BTreeSet<String> {
    let mut changed: BTreeMap<String, Option<&PathBuf>> = deleted
        .iter()
        .filter(|key| key.ends_with(".blood"))
        .map(|key| (key.clone(), None))
        .collect();
    for path in targets {
        let text = path.to_string_lossy();
        if text.ends_with(".blood")
            && let Some(key) = identity(&text)
        {
            changed.insert(key, Some(path));
        }
    }
    if changed.is_empty() {
        return BTreeSet::new();
    }
    let mut stored: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for node in stored_nodes {
        let file = rs(node, "source_file");
        if file.ends_with(".blood")
            && crate::build::is_ast_tier(node)
            && let Some(key) = identity(file).filter(|key| changed.contains_key(key))
        {
            stored.entry(key).or_default().push(node);
        }
    }
    let mut differing = BTreeSet::new();
    for (key, path) in changed {
        let nodes = stored.remove(&key).unwrap_or_default();
        let before = declarations(nodes.into_iter(), stored_edges);
        let after = path.map_or_else(BTreeMap::new, |path| {
            let result = crate::extract::extract_file(path, None);
            let list = |key: &str| result[key].as_array().map_or(&[][..], Vec::as_slice);
            declarations(list("nodes").iter(), list("edges"))
        });
        for (one, other) in [(&before, &after), (&after, &before)] {
            differing.extend(
                one.iter()
                    .filter(|(name, count)| other.get(*name) != Some(*count))
                    .map(|(name, _)| name.clone()),
            );
        }
    }
    differing
}

/// Whether the text of `path` has all the words of one of `declarations`.
pub(crate) fn may_name(path: &Path, declarations: &BTreeSet<String>) -> bool {
    crate::extractors::base::read_source_text(path, false).is_ok_and(|text| {
        let used = words(&text);
        declarations.iter().any(|name| {
            let name = words(name);
            !name.is_empty() && name.is_subset(&used)
        })
    })
}

pub fn dispatch(request: &Value) -> Result<Value> {
    match request["operation"].as_str().unwrap_or("") {
        "blood_dispatch.resolve" => {
            crate::interface_dispatch::resolve_request(request, resolve_blood_dispatch_calls)
        }
        _ => Err("Unknown Blood dispatch operation".into()),
    }
}
