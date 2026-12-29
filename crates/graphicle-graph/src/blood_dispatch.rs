// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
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

pub fn dispatch(request: &Value) -> Result<Value> {
    match request["operation"].as_str().unwrap_or("") {
        "blood_dispatch.resolve" => {
            crate::interface_dispatch::resolve_request(request, resolve_blood_dispatch_calls)
        }
        _ => Err("Unknown Blood dispatch operation".into()),
    }
}
